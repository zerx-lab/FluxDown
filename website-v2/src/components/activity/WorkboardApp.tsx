/**
 * 作者工作看板主视图（面向普通用户的透明研发视图）：
 * - 浏览器端 sessionStorage 缓存（5 分钟新鲜期）+ 服务端 10 分钟 SWR 缓存，切换页面秒开
 * - 4 格精炼 KPI → 30 天每日提交与代码量柱状图 + 活跃热力带 → 实时构建（仅在有运行中任务时显示，绝不显示失败）
 *   → 正在推进的改进（PR）→ 用户友好的近期更新动态
 */
import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Activity,
  ArrowUpRight,
  CheckCircle2,
  Clock,
  FileCode2,
  Flame,
  GitCommitHorizontal,
  GitMerge,
  GitPullRequest,
  GitPullRequestDraft,
  Loader2,
  RefreshCw,
} from "lucide-react";
import { activity } from "@/i18n/messages/activity";
import type { Lang } from "@/i18n/config";
import { href } from "@/i18n/routing";
import { withBase } from "@/lib/base";
import {
  formatCompactNumber,
  formatDuration,
  type ActionRunItem,
  type ActivityPayload,
  type DailyBucket,
  type PullRequestItem,
} from "@/lib/activity";
import { LabelChip, Placeholder, Spinner, intlLocale, timeAgo } from "@/components/community/shared";

interface Props {
  lang: Lang;
}

type ChartMode = "commits" | "lines";
type PrTab = "open" | "merged";

const CLIENT_CACHE_KEY = "fd:activity:workboard:v2";
const CLIENT_CACHE_TTL_MS = 5 * 60 * 1000;

interface ClientCacheRecord {
  savedAt: number;
  data: ActivityPayload;
}

function readClientCache(): { data: ActivityPayload; fresh: boolean } | null {
  if (typeof window === "undefined") return null;
  try {
    const raw = window.sessionStorage.getItem(CLIENT_CACHE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as ClientCacheRecord;
    if (!parsed?.data || typeof parsed.savedAt !== "number") return null;
    return {
      data: parsed.data,
      fresh: Date.now() - parsed.savedAt <= CLIENT_CACHE_TTL_MS,
    };
  } catch {
    return null;
  }
}

function writeClientCache(data: ActivityPayload): void {
  if (typeof window === "undefined") return;
  try {
    const record: ClientCacheRecord = { savedAt: Date.now(), data };
    window.sessionStorage.setItem(CLIENT_CACHE_KEY, JSON.stringify(record));
  } catch {
    // storage quota or private mode
  }
}

function heatLevel(commits: number, maxCommits: number): 0 | 1 | 2 | 3 | 4 {
  if (commits <= 0 || maxCommits <= 0) return 0;
  const ratio = commits / maxCommits;
  if (ratio <= 0.25) return 1;
  if (ratio <= 0.5) return 2;
  if (ratio <= 0.75) return 3;
  return 4;
}

function isRunActive(status: string): boolean {
  return status === "in_progress" || status === "queued" || status === "waiting" || status === "pending";
}

type CommitKind = "feat" | "fix" | "perf" | "refactor" | "docs" | "other";

/** 把 conventional commit 标题整理为用户友好的分类标签 + 干净说明。 */
function parseCommitHeadline(raw: string): { kind: CommitKind; scope: string | null; text: string } {
  const m = /^(feat|fix|perf|refactor|style|docs|chore|ci|build|test)(?:\(([^)]+)\))?!?:\s*(.+)$/i.exec(
    raw.trim(),
  );
  if (!m) {
    return { kind: "other", scope: null, text: raw.trim() };
  }
  const type = m[1].toLowerCase();
  const scope = m[2]?.trim() || null;
  const text = m[3].trim();
  if (type === "feat") return { kind: "feat", scope, text };
  if (type === "fix") return { kind: "fix", scope, text };
  if (type === "perf") return { kind: "perf", scope, text };
  if (type === "refactor" || type === "style") return { kind: "refactor", scope, text };
  if (type === "docs") return { kind: "docs", scope, text };
  return { kind: "other", scope, text };
}

/** 清理 PR 标题里内部流程前缀（如【待处理】），面向用户更整洁。 */
function cleanPrTitle(raw: string): string {
  return raw.replace(/^【[^】]+】\s*/, "").trim();
}

/** 30 天柱状图（提交次数 / 代码行数切换）+ 活跃热力带。 */
function CadenceChart({
  daily,
  mode,
  onModeChange,
  t,
}: {
  daily: readonly DailyBucket[];
  mode: ChartMode;
  onModeChange: (m: ChartMode) => void;
  t: (typeof activity)[Lang]["chart"];
}) {
  const [activeIdx, setActiveIdx] = useState<number | null>(null);

  const maxCommits = useMemo(() => Math.max(1, ...daily.map((d) => d.commits)), [daily]);
  const maxAdd = useMemo(() => Math.max(1, ...daily.map((d) => d.additions)), [daily]);
  const maxDel = useMemo(() => Math.max(1, ...daily.map((d) => d.deletions)), [daily]);
  const maxSide = Math.max(maxAdd, maxDel);

  const activeDay = useMemo(() => {
    if (activeIdx !== null && daily[activeIdx]) return daily[activeIdx];
    for (let i = daily.length - 1; i >= 0; i--) {
      if (daily[i].commits > 0) return daily[i];
    }
    return daily[daily.length - 1] ?? null;
  }, [activeIdx, daily]);

  const activeDaysCount = useMemo(() => daily.filter((d) => d.commits > 0).length, [daily]);
  const totalCommits = useMemo(() => daily.reduce((acc, d) => acc + d.commits, 0), [daily]);
  const avgPerActive = activeDaysCount > 0 ? (totalCommits / activeDaysCount).toFixed(1) : "0";

  const W = 900;
  const H = 204;
  const padL = 46;
  const padR = 14;
  const padT = 14;
  const padB = 26;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;
  const n = Math.max(1, daily.length);
  const slotW = plotW / n;
  const barW = Math.max(6, Math.min(18, slotW * 0.62));
  const midY = padT + plotH * 0.56;

  return (
    <section className="wb-panel">
      <div className="wb-panel-head">
        <div className="min-w-0">
          <p className="wb-eyebrow">{t.eyebrow}</p>
          <h2 className="wb-panel-title">{t.title}</h2>
        </div>
        <div className="wb-panel-controls">
          <span className="wb-chip-muted font-mono tabular-nums">{t.avgPerDay(avgPerActive)}</span>
          <div className="wb-seg" role="tablist" aria-label={t.title}>
            <button
              type="button"
              role="tab"
              aria-selected={mode === "commits"}
              onClick={() => onModeChange("commits")}
            >
              {t.modeCommits}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mode === "lines"}
              onClick={() => onModeChange("lines")}
            >
              {t.modeLines}
            </button>
          </div>
        </div>
      </div>

      {/* 选中日读数条 */}
      <div className="wb-inspect-bar" aria-live="polite">
        {activeDay ? (
          <>
            <span className="wb-inspect-date font-mono tabular-nums">{activeDay.date}</span>
            <span className="wb-inspect-sep" aria-hidden="true" />
            <span className="wb-inspect-stat">
              <GitCommitHorizontal aria-hidden size={13} className="text-accent-ink" />
              <strong className="font-mono tabular-nums">{activeDay.commits}</strong>
              <span className="text-muted">{t.commits}</span>
            </span>
            <span className="wb-inspect-stat font-mono tabular-nums">
              <span className="text-ok">+{formatCompactNumber(activeDay.additions)}</span>
              <span className="text-subtle">/</span>
              <span className="text-danger">-{formatCompactNumber(activeDay.deletions)}</span>
            </span>
            <span className="wb-inspect-stat">
              <FileCode2 aria-hidden size={13} className="text-subtle" />
              <strong className="font-mono tabular-nums">{activeDay.changedFiles}</strong>
              <span className="text-muted">{t.files}</span>
            </span>
          </>
        ) : (
          <span className="text-muted text-[13px]">{t.hoverHint}</span>
        )}
      </div>

      {totalCommits === 0 ? (
        <Placeholder className="my-4">{t.noActivity}</Placeholder>
      ) : (
        <div className="wb-chart-wrap" onMouseLeave={() => setActiveIdx(null)}>
          <svg
            viewBox={`0 0 ${W} ${H}`}
            className="wb-chart-svg"
            role="img"
            aria-label={t.title}
          >
            {mode === "commits" ? (
              <>
                {[0, 0.5, 1].map((frac) => {
                  const y = padT + plotH * (1 - frac);
                  const val = Math.round(maxCommits * frac);
                  return (
                    <g key={frac}>
                      <line
                        x1={padL}
                        x2={W - padR}
                        y1={y}
                        y2={y}
                        className={frac === 0 ? "wb-axis-base" : "wb-axis-grid"}
                      />
                      <text x={padL - 8} y={y + 3.5} textAnchor="end" className="wb-axis-text">
                        {val}
                      </text>
                    </g>
                  );
                })}
              </>
            ) : (
              <>
                <line x1={padL} x2={W - padR} y1={padT} y2={padT} className="wb-axis-grid" />
                <line x1={padL} x2={W - padR} y1={midY} y2={midY} className="wb-axis-base" />
                <line x1={padL} x2={W - padR} y1={padT + plotH} y2={padT + plotH} className="wb-axis-grid" />
                <text x={padL - 8} y={padT + 4} textAnchor="end" className="wb-axis-text wb-axis-ok">
                  +{formatCompactNumber(maxSide)}
                </text>
                <text x={padL - 8} y={midY + 3.5} textAnchor="end" className="wb-axis-text">
                  0
                </text>
                <text x={padL - 8} y={padT + plotH + 3} textAnchor="end" className="wb-axis-text wb-axis-del">
                  -{formatCompactNumber(maxSide)}
                </text>
              </>
            )}

            {daily.map((d, i) => {
              const cx = padL + slotW * i + slotW / 2;
              const x = cx - barW / 2;
              const isSelected = activeDay?.date === d.date;
              const showTick = i === 0 || i === daily.length - 1 || i % 5 === 0;

              let barNode: React.ReactNode = null;
              if (mode === "commits") {
                const h = d.commits > 0 ? Math.max(4, (d.commits / maxCommits) * plotH) : 2;
                const y = padT + plotH - h;
                barNode = (
                  <rect
                    x={x}
                    y={y}
                    width={barW}
                    height={h}
                    rx={3}
                    className={
                      d.commits === 0
                        ? "wb-bar-zero"
                        : isSelected
                          ? "wb-bar-commit wb-bar-active"
                          : "wb-bar-commit"
                    }
                  />
                );
              } else {
                const upSpace = midY - padT - 2;
                const downSpace = padT + plotH - midY - 2;
                const addH = d.additions > 0 ? Math.max(3, (d.additions / maxSide) * upSpace) : 0;
                const delH = d.deletions > 0 ? Math.max(3, (d.deletions / maxSide) * downSpace) : 0;
                barNode = (
                  <>
                    {addH > 0 && (
                      <rect
                        x={x}
                        y={midY - addH}
                        width={barW}
                        height={addH}
                        rx={2.5}
                        className={isSelected ? "wb-bar-add wb-bar-active" : "wb-bar-add"}
                      />
                    )}
                    {delH > 0 && (
                      <rect
                        x={x}
                        y={midY + 1}
                        width={barW}
                        height={delH}
                        rx={2.5}
                        className={isSelected ? "wb-bar-del wb-bar-active" : "wb-bar-del"}
                      />
                    )}
                    {addH === 0 && delH === 0 && (
                      <rect x={x} y={midY - 1} width={barW} height={2} rx={1} className="wb-bar-zero" />
                    )}
                  </>
                );
              }

              return (
                <g
                  key={d.date}
                  className="wb-bar-group"
                  tabIndex={0}
                  role="button"
                  aria-label={t.daySummary(
                    d.date,
                    d.commits,
                    formatCompactNumber(d.additions),
                    formatCompactNumber(d.deletions),
                    d.changedFiles,
                  )}
                  onMouseEnter={() => setActiveIdx(i)}
                  onFocus={() => setActiveIdx(i)}
                >
                  <rect x={padL + slotW * i} y={padT} width={slotW} height={plotH} fill="transparent" />
                  {isSelected && (
                    <line x1={cx} x2={cx} y1={padT} y2={padT + plotH} className="wb-guide-line" />
                  )}
                  {barNode}
                  {showTick && (
                    <text
                      x={cx}
                      y={H - 6}
                      textAnchor="middle"
                      className={isSelected ? "wb-axis-text wb-axis-text-active" : "wb-axis-text"}
                    >
                      {d.date.slice(5)}
                    </text>
                  )}
                </g>
              );
            })}
          </svg>
        </div>
      )}

      {/* 30 天活跃热力带 */}
      <div className="wb-heat-row">
        <span className="wb-heat-label">{t.heatmapTitle}</span>
        <div className="wb-heat-strip" role="list" aria-label={t.heatmapTitle}>
          {daily.map((d, i) => {
            const lvl = heatLevel(d.commits, maxCommits);
            const selected = activeDay?.date === d.date;
            return (
              <button
                key={d.date}
                type="button"
                role="listitem"
                data-level={lvl}
                data-selected={selected ? "true" : undefined}
                className="wb-heat-cell"
                title={t.daySummary(
                  d.date,
                  d.commits,
                  formatCompactNumber(d.additions),
                  formatCompactNumber(d.deletions),
                  d.changedFiles,
                )}
                aria-label={t.daySummary(
                  d.date,
                  d.commits,
                  formatCompactNumber(d.additions),
                  formatCompactNumber(d.deletions),
                  d.changedFiles,
                )}
                onMouseEnter={() => setActiveIdx(i)}
                onFocus={() => setActiveIdx(i)}
              />
            );
          })}
        </div>
        <div className="wb-heat-legend" aria-hidden="true">
          <span>{t.less}</span>
          {[0, 1, 2, 3, 4].map((lvl) => (
            <i key={lvl} className="wb-heat-swatch" data-level={lvl} />
          ))}
          <span>{t.more}</span>
        </div>
      </div>
    </section>
  );
}

/** 实时构建卡片：仅在存在运行中 / 排队中任务时渲染，绝不显示失败或空态。 */
function ActiveBuildsPanel({
  runs,
  lang,
  t,
}: {
  runs: readonly ActionRunItem[];
  lang: Lang;
  t: (typeof activity)[Lang]["liveBuilds"];
}) {
  if (runs.length === 0) return null;
  const locale = intlLocale(lang);

  return (
    <section className="wb-panel wb-panel-live">
      <div className="wb-panel-head">
        <div className="min-w-0">
          <p className="wb-eyebrow">{t.eyebrow}</p>
          <h2 className="wb-panel-title">{t.title}</h2>
        </div>
        <span className="wb-pill-warn font-mono tabular-nums">
          <span className="wb-dot wb-dot-warn" aria-hidden="true" />
          {t.badgeRunning(runs.length)}
        </span>
      </div>

      <ul className="wb-feed-list">
        {runs.map((run) => {
          const isRunning = run.status === "in_progress";
          return (
            <li key={run.id}>
              <a
                href={run.url}
                target="_blank"
                rel="noopener noreferrer"
                className="wb-feed-row"
              >
                {isRunning ? (
                  <Loader2 aria-hidden size={16} className="animate-spin text-warn shrink-0 mt-0.5" />
                ) : (
                  <Clock aria-hidden size={16} className="text-warn shrink-0 mt-0.5" />
                )}
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2 min-w-0">
                    <span className="wb-feed-title truncate">{run.name}</span>
                    <span className="wb-badge-warn shrink-0">
                      {isRunning ? t.statusRunning : t.statusQueued}
                    </span>
                  </div>
                  <div className="wb-feed-meta">
                    <span className="truncate">{run.displayTitle}</span>
                    <span className="ml-auto shrink-0 font-mono tabular-nums">
                      {formatDuration(run.durationSec, locale)}
                    </span>
                  </div>
                </div>
              </a>
            </li>
          );
        })}
      </ul>
    </section>
  );
}

/** 正在推进的改进（Pull Requests），面向用户精简展示。 */
function PullRequestsPanel({
  data,
  lang,
  t,
}: {
  data: ActivityPayload["pullRequests"];
  lang: Lang;
  t: (typeof activity)[Lang]["prs"];
}) {
  const [tab, setTab] = useState<PrTab>(data.open.length > 0 ? "open" : "merged");
  const list: PullRequestItem[] = tab === "open" ? data.open : data.recentMerged;

  return (
    <section className="wb-panel">
      <div className="wb-panel-head">
        <div className="min-w-0">
          <p className="wb-eyebrow">{t.eyebrow}</p>
          <h2 className="wb-panel-title">{t.title}</h2>
        </div>
        <div className="wb-seg" role="tablist" aria-label={t.title}>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "open"}
            onClick={() => setTab("open")}
          >
            {t.openTab(data.openTotal)}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "merged"}
            onClick={() => setTab("merged")}
          >
            {t.mergedTab(data.recentMerged.length)}
          </button>
        </div>
      </div>

      {list.length === 0 ? (
        <Placeholder className="my-4">
          {tab === "open" ? (
            <div className="flex flex-col items-center gap-1.5 text-center">
              <CheckCircle2 aria-hidden size={20} className="text-ok mb-1" />
              <p className="text-[14px] font-medium text-fg">{t.emptyOpenTitle}</p>
              <p className="text-[13px] text-muted max-w-[38ch]">{t.emptyOpenDesc}</p>
            </div>
          ) : (
            t.emptyMerged
          )}
        </Placeholder>
      ) : (
        <ul className="wb-feed-list">
          {list.map((pr) => (
            <li key={`${pr.state}-${pr.number}`}>
              <a
                href={pr.url}
                target="_blank"
                rel="noopener noreferrer"
                className="wb-feed-row"
              >
                {pr.state === "MERGED" ? (
                  <GitMerge aria-hidden size={15} className="text-accent-ink shrink-0 mt-0.5" />
                ) : pr.isDraft ? (
                  <GitPullRequestDraft aria-hidden size={15} className="text-subtle shrink-0 mt-0.5" />
                ) : (
                  <GitPullRequest aria-hidden size={15} className="text-ok shrink-0 mt-0.5" />
                )}
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2 min-w-0">
                    <span className="wb-feed-title truncate">{cleanPrTitle(pr.title)}</span>
                    <span className="wb-badge-mono shrink-0">
                      {pr.state === "MERGED" ? t.merged : pr.isDraft ? t.draft : t.inReview}
                    </span>
                  </div>
                  <div className="wb-feed-meta">
                    {pr.authorLogin && (
                      <span className="inline-flex items-center gap-1.5">
                        {pr.authorAvatarUrl && (
                          <img
                            src={pr.authorAvatarUrl}
                            alt=""
                            width={15}
                            height={15}
                            loading="lazy"
                            className="rounded-full"
                          />
                        )}
                        <span>{pr.authorLogin}</span>
                      </span>
                    )}
                    <span aria-hidden="true">·</span>
                    <span className="font-mono tabular-nums text-ok">+{formatCompactNumber(pr.additions)}</span>
                    <span className="font-mono tabular-nums text-danger">-{formatCompactNumber(pr.deletions)}</span>
                    <span className="ml-auto shrink-0 font-mono tabular-nums">
                      <time dateTime={pr.mergedAt ?? pr.updatedAt}>
                        {timeAgo(pr.mergedAt ?? pr.updatedAt, lang)}
                      </time>
                    </span>
                  </div>
                  {pr.labels.length > 0 && (
                    <div className="mt-1.5 flex flex-wrap gap-1">
                      {pr.labels.map((lb) => (
                        <LabelChip key={lb.name} name={lb.name} color={lb.color} />
                      ))}
                    </div>
                  )}
                </div>
              </a>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

export default function WorkboardApp({ lang }: Props) {
  const t = activity[lang];
  const [data, setData] = useState<ActivityPayload | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [chartMode, setChartMode] = useState<ChartMode>("commits");

  const fetchRemote = useCallback(async (silent = false) => {
    if (!silent) setLoading(true);
    setError(null);
    try {
      const res = await fetch(withBase("/api/activity"));
      const json = (await res.json()) as ActivityPayload & { error?: string };
      if (!res.ok) {
        throw new Error(json.error || `HTTP ${res.status}`);
      }
      setData(json);
      writeClientCache(json);
    } catch (err) {
      if (!silent) {
        setError(err instanceof Error ? err.message : "Failed to load");
      }
    } finally {
      if (!silent) setLoading(false);
    }
  }, []);

  useEffect(() => {
    const cached = readClientCache();
    if (cached) {
      setData(cached.data);
      setLoading(false);
      // 缓存未过期则直接复用，过期后后台静默更新
      if (!cached.fresh) {
        void fetchRemote(true);
      }
      return;
    }
    void fetchRemote(false);
  }, [fetchRemote]);

  const activeRuns = useMemo(
    () => (data?.actions.available ? data.actions.runs.filter((r) => isRunActive(r.status)) : []),
    [data],
  );

  if (loading && !data) {
    return (
      <div className="wb-board">
        <Placeholder className="py-16">
          <Spinner className="mr-2" />
          <span>{t.state.loading}</span>
        </Placeholder>
      </div>
    );
  }

  if (error && !data) {
    return (
      <div className="wb-board">
        <Placeholder tone="error" className="py-14 flex-col gap-3">
          <p className="font-medium text-fg">{t.state.errorTitle}</p>
          <p className="text-[13px] font-mono opacity-80">{error}</p>
          <button type="button" className="btn btn-secondary btn-sm mt-1" onClick={() => void fetchRemote(false)}>
            <RefreshCw aria-hidden size={14} />
            {t.state.retry}
          </button>
        </Placeholder>
      </div>
    );
  }

  if (!data) return null;

  const { summary, daily } = data;
  const totalVolume = summary.last30d.additions + summary.last30d.deletions;
  const addRatio = totalVolume > 0 ? Math.round((summary.last30d.additions / totalVolume) * 100) : 50;
  const netSign = summary.last30d.netLines >= 0 ? "+" : "";

  const kindMeta: Record<CommitKind, { label: string; cls: string }> = {
    feat: { label: t.updates.kindFeat, cls: "wb-kind-feat" },
    fix: { label: t.updates.kindFix, cls: "wb-kind-fix" },
    perf: { label: t.updates.kindPerf, cls: "wb-kind-perf" },
    refactor: { label: t.updates.kindRefactor, cls: "wb-kind-refactor" },
    docs: { label: t.updates.kindDocs, cls: "wb-kind-docs" },
    other: { label: t.updates.kindOther, cls: "wb-kind-other" },
  };

  return (
    <div className="wb-board">
      {/* 第 1 层：4 格用户友好工作量 KPI 概览 */}
      <section className="wb-kpi-grid" aria-label={t.eyebrow}>
        {/* 1. 近 30 天提交 */}
        <article className="wb-kpi">
          <div className="wb-kpi-top">
            <span className="wb-kpi-label">
              <GitCommitHorizontal aria-hidden size={14} className="text-accent-ink" />
              {t.kpi.commitsLabel}
            </span>
            <span className={summary.today.commits > 0 ? "wb-pill-ok font-mono" : "wb-badge-mono"}>
              {t.kpi.todayBadge(summary.today.commits)}
            </span>
          </div>
          <div className="wb-kpi-value font-mono tabular-nums">
            {formatCompactNumber(summary.last30d.commits)}
          </div>
          <div className="wb-kpi-foot">
            <span>{t.kpi.last7dSub(summary.last7d.commits)}</span>
          </div>
        </article>

        {/* 2. 近 30 天代码量 */}
        <article className="wb-kpi">
          <div className="wb-kpi-top">
            <span className="wb-kpi-label">
              <Activity aria-hidden size={14} className="text-ok" />
              {t.kpi.codeVolumeLabel}
            </span>
          </div>
          <div className="wb-kpi-diff font-mono tabular-nums">
            <span className="text-ok">+{formatCompactNumber(summary.last30d.additions)}</span>
            <span className="text-danger">-{formatCompactNumber(summary.last30d.deletions)}</span>
          </div>
          <div className="wb-ratio-bar" aria-hidden="true">
            <span className="wb-ratio-add" style={{ width: `${addRatio}%` }} />
            <span className="wb-ratio-del" style={{ width: `${100 - addRatio}%` }} />
          </div>
          <div className="wb-kpi-foot">
            <span className="font-mono tabular-nums">
              {t.kpi.netLines(`${netSign}${formatCompactNumber(summary.last30d.netLines)}`)} ·{" "}
              {t.kpi.filesChanged(formatCompactNumber(summary.last30d.changedFiles))}
            </span>
          </div>
        </article>

        {/* 3. 持续开发连击 */}
        <article className="wb-kpi">
          <div className="wb-kpi-top">
            <span className="wb-kpi-label">
              <Flame aria-hidden size={14} className="text-warn" />
              {t.kpi.streakLabel}
            </span>
            <span className="wb-badge-mono">{t.kpi.streakBest(summary.longestStreak)}</span>
          </div>
          <div className="wb-kpi-value font-mono tabular-nums">
            {summary.currentStreak}
            <span className="wb-kpi-unit">{t.kpi.streakUnit}</span>
          </div>
          <div className="wb-kpi-foot">
            <span>{t.kpi.streakSub(summary.last30d.activeDays, data.windowDays)}</span>
          </div>
        </article>

        {/* 4. 进行中的改进 */}
        <article className="wb-kpi">
          <div className="wb-kpi-top">
            <span className="wb-kpi-label">
              <GitPullRequest aria-hidden size={14} className="text-accent-ink" />
              {t.kpi.prsLabel}
            </span>
            <span className="wb-badge-mono">
              {t.kpi.prBreakdown(data.pullRequests.readyCount, data.pullRequests.draftCount)}
            </span>
          </div>
          <div className="wb-kpi-value font-mono tabular-nums">
            {data.pullRequests.openTotal}
          </div>
          <div className="wb-kpi-foot">
            <span>{t.kpi.prMergedSub(data.pullRequests.mergedLast7d, data.pullRequests.mergedLast30d)}</span>
          </div>
        </article>
      </section>

      {/* 第 2 层：30 天每日研发节奏图 */}
      <CadenceChart daily={daily} mode={chartMode} onModeChange={setChartMode} t={t.chart} />

      {/* 第 3 层：实时构建（仅在有运行中任务时显示）+ 进行中的改进 */}
      {activeRuns.length > 0 ? (
        <div className="wb-split">
          <ActiveBuildsPanel runs={activeRuns} lang={lang} t={t.liveBuilds} />
          <PullRequestsPanel data={data.pullRequests} lang={lang} t={t.prs} />
        </div>
      ) : (
        <PullRequestsPanel data={data.pullRequests} lang={lang} t={t.prs} />
      )}

      {/* 第 4 层：面向用户的近期更新动态 */}
      <section className="wb-panel">
        <div className="wb-panel-head">
          <div className="min-w-0">
            <p className="wb-eyebrow">{t.updates.eyebrow}</p>
            <h2 className="wb-panel-title">{t.updates.title}</h2>
          </div>
          <span className="wb-meta-note font-mono">{t.updates.timezoneNote}</span>
        </div>

        {data.commits.length === 0 ? (
          <Placeholder className="my-4">{t.updates.empty}</Placeholder>
        ) : (
          <ul className="wb-update-list">
            {data.commits.slice(0, 16).map((c) => {
              const parsed = parseCommitHeadline(c.headline);
              const badge = kindMeta[parsed.kind];
              return (
                <li key={c.oid}>
                  <a
                    href={c.url}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="wb-update-row"
                  >
                    <span className={`wb-kind ${badge.cls}`}>{badge.label}</span>
                    <span className="wb-update-text" title={c.headline}>
                      {parsed.scope && <span className="wb-update-scope">{parsed.scope}</span>}
                      <span>{parsed.text}</span>
                    </span>
                    <span className="wb-update-stats font-mono tabular-nums">
                      <span className="text-ok">+{formatCompactNumber(c.additions)}</span>
                      <span className="text-danger">-{formatCompactNumber(c.deletions)}</span>
                    </span>
                    <time dateTime={c.committedDate} className="wb-update-time font-mono tabular-nums">
                      {timeAgo(c.committedDate, lang)}
                    </time>
                  </a>
                </li>
              );
            })}
          </ul>
        )}
      </section>

      {/* 极简底部数据来源注脚 */}
      <footer className="wb-board-foot">
        <span>{t.metaBar.liveLabel}</span>
        <span aria-hidden="true">·</span>
        <span className="font-mono tabular-nums">{t.metaBar.updatedAt(timeAgo(data.generatedAt, lang))}</span>
        <span aria-hidden="true">·</span>
        <a
          href={data.repo.url}
          target="_blank"
          rel="noopener noreferrer"
          className="wb-foot-link"
        >
          <span>{t.metaBar.viewGithub}</span>
          <ArrowUpRight size={12} aria-hidden />
        </a>
        <span aria-hidden="true">·</span>
        <a href={href("/room", lang)} className="wb-foot-link">
          <span>{t.metaBar.viewRoom}</span>
        </a>
      </footer>
    </div>
  );
}
