/**
 * GET /api/activity[?refresh=1]
 *
 * 聚合主仓库（GITHUB_REPO）近 30 天开发工作量、当前运行中的 GitHub Actions 与进行中的 Pull Request：
 * - 最多翻 10 页 GraphQL（1000 条提交），完整覆盖高频开发下的 30 天窗口
 * - 双层服务端 SWR 缓存：10 分钟内直接命中；10~60 分钟立即返回旧缓存并后台静默刷新，兼顾首屏秒开与 GitHub 配额
 * - Actions 仅向前端暴露运行中 / 排队中的任务，过滤失败与历史噪音
 */

import type { APIRoute } from "astro";
import { graphql } from "@octokit/graphql";
import { GITHUB_TOKEN, GITHUB_REPO } from "astro:env/server";
import { MAIN_REPO } from "@/lib/ecosystem";
import {
  ACTIVITY_TIMEZONE,
  ACTIVITY_WINDOW_DAYS,
  aggregateCommits,
  computeRunDurationSec,
  isBotAuthor,
  pickPrimaryAuthor,
  summarizeActionRuns,
  type ActionRunItem,
  type ActivityPayload,
  type CheckState,
  type CommitEntry,
  type PullRequestItem,
} from "@/lib/activity";

export const prerender = false;

const FRESH_TTL_MS = 10 * 60 * 1000; // 10 分钟新鲜期
const STALE_TTL_MS = 60 * 60 * 1000; // 60 分钟内可先返旧值再后台刷新
const REFRESH_COOLDOWN_MS = 60 * 1000;
const MAX_COMMIT_PAGES = 10;
const RECENT_COMMITS_LIMIT = 24;

let cachedPayload: { data: ActivityPayload; savedAt: number } | null = null;
let lastForceRefreshAt = 0;
let inflight: Promise<ActivityPayload> | null = null;

// ── GraphQL 响应类型 ──

interface GqlCommitNode {
  oid: string;
  abbreviatedOid: string;
  messageHeadline: string;
  committedDate: string;
  additions: number;
  deletions: number;
  changedFilesIfAvailable: number | null;
  url: string;
  author: {
    name: string | null;
    user: { login: string; avatarUrl: string } | null;
  } | null;
}

interface GqlPrNode {
  number: number;
  title: string;
  url: string;
  isDraft: boolean;
  createdAt: string;
  updatedAt: string;
  mergedAt: string | null;
  additions: number;
  deletions: number;
  changedFiles: number;
  headRefName: string;
  baseRefName: string;
  author: { login: string; avatarUrl: string } | null;
  labels: { nodes: { name: string; color: string }[] };
  commits?: {
    nodes: { commit: { statusCheckRollup: { state: string } | null } }[];
  };
}

interface GqlWorkboardResponse {
  repository: {
    nameWithOwner: string;
    url: string;
    stargazerCount: number;
    openIssues: { totalCount: number };
    defaultBranchRef: {
      name: string;
      target: {
        history: {
          pageInfo: { hasNextPage: boolean; endCursor: string | null };
          nodes: GqlCommitNode[];
        };
      };
    } | null;
    openPrs: {
      totalCount: number;
      nodes: GqlPrNode[];
    };
    mergedPrs: {
      nodes: GqlPrNode[];
    };
  } | null;
}

interface GqlMoreCommitsResponse {
  repository: {
    defaultBranchRef: {
      target: {
        history: {
          pageInfo: { hasNextPage: boolean; endCursor: string | null };
          nodes: GqlCommitNode[];
        };
      };
    } | null;
  } | null;
}

interface RestWorkflowRun {
  id: number;
  name: string | null;
  display_title: string | null;
  head_branch: string | null;
  head_sha: string;
  event: string;
  status: string | null;
  conclusion: string | null;
  created_at: string;
  updated_at: string;
  run_started_at: string | null;
  html_url: string;
  run_number: number;
  actor: { login: string; avatar_url: string } | null;
}

const QUERY_WORKBOARD = `
  query Workboard($owner: String!, $name: String!, $since: GitTimestamp!) {
    repository(owner: $owner, name: $name) {
      nameWithOwner
      url
      stargazerCount
      openIssues: issues(states: [OPEN]) {
        totalCount
      }
      defaultBranchRef {
        name
        target {
          ... on Commit {
            history(first: 100, since: $since) {
              pageInfo {
                hasNextPage
                endCursor
              }
              nodes {
                oid
                abbreviatedOid
                messageHeadline
                committedDate
                additions
                deletions
                changedFilesIfAvailable
                url
                author {
                  name
                  user {
                    login
                    avatarUrl
                  }
                }
              }
            }
          }
        }
      }
      openPrs: pullRequests(
        states: [OPEN]
        first: 30
        orderBy: { field: UPDATED_AT, direction: DESC }
      ) {
        totalCount
        nodes {
          number
          title
          url
          isDraft
          createdAt
          updatedAt
          mergedAt
          additions
          deletions
          changedFiles
          headRefName
          baseRefName
          author {
            login
            avatarUrl
          }
          labels(first: 5) {
            nodes {
              name
              color
            }
          }
          commits(last: 1) {
            nodes {
              commit {
                statusCheckRollup {
                  state
                }
              }
            }
          }
        }
      }
      mergedPrs: pullRequests(
        states: [MERGED]
        first: 20
        orderBy: { field: UPDATED_AT, direction: DESC }
      ) {
        nodes {
          number
          title
          url
          isDraft
          createdAt
          updatedAt
          mergedAt
          additions
          deletions
          changedFiles
          headRefName
          baseRefName
          author {
            login
            avatarUrl
          }
          labels(first: 4) {
            nodes {
              name
              color
            }
          }
        }
      }
    }
  }
`;

const QUERY_MORE_COMMITS = `
  query WorkboardMoreCommits(
    $owner: String!
    $name: String!
    $since: GitTimestamp!
    $after: String!
  ) {
    repository(owner: $owner, name: $name) {
      defaultBranchRef {
        target {
          ... on Commit {
            history(first: 100, since: $since, after: $after) {
              pageInfo {
                hasNextPage
                endCursor
              }
              nodes {
                oid
                abbreviatedOid
                messageHeadline
                committedDate
                additions
                deletions
                changedFilesIfAvailable
                url
                author {
                  name
                  user {
                    login
                    avatarUrl
                  }
                }
              }
            }
          }
        }
      }
    }
  }
`;

function parseRepoSlug(): { owner: string; name: string } {
  const raw = (GITHUB_REPO && GITHUB_REPO !== "user/x_down" ? GITHUB_REPO : MAIN_REPO).trim();
  const [owner, name] = raw.split("/");
  if (!owner || !name) {
    const [fallbackOwner, fallbackName] = MAIN_REPO.split("/");
    return { owner: fallbackOwner, name: fallbackName };
  }
  return { owner, name };
}

function mapCommitNode(node: GqlCommitNode): CommitEntry {
  const authorLogin = node.author?.user?.login ?? null;
  const authorName = node.author?.name?.trim() || authorLogin || "Unknown";
  return {
    oid: node.oid,
    shortOid: node.abbreviatedOid,
    headline: node.messageHeadline,
    committedDate: node.committedDate,
    additions: node.additions ?? 0,
    deletions: node.deletions ?? 0,
    changedFiles: node.changedFilesIfAvailable ?? 0,
    url: node.url,
    authorLogin,
    authorName,
    authorAvatarUrl: node.author?.user?.avatarUrl ?? null,
    isBot: isBotAuthor(authorLogin, authorName),
  };
}

function normalizeCheckState(raw: string | null | undefined): CheckState {
  if (
    raw === "SUCCESS" ||
    raw === "FAILURE" ||
    raw === "PENDING" ||
    raw === "ERROR" ||
    raw === "EXPECTED"
  ) {
    return raw;
  }
  return null;
}

function mapPrNode(node: GqlPrNode, state: "OPEN" | "MERGED"): PullRequestItem {
  const rollupState = node.commits?.nodes?.[0]?.commit?.statusCheckRollup?.state;
  return {
    number: node.number,
    title: node.title,
    url: node.url,
    isDraft: node.isDraft,
    state,
    createdAt: node.createdAt,
    updatedAt: node.updatedAt,
    mergedAt: node.mergedAt,
    additions: node.additions ?? 0,
    deletions: node.deletions ?? 0,
    changedFiles: node.changedFiles ?? 0,
    headRefName: node.headRefName,
    baseRefName: node.baseRefName,
    authorLogin: node.author?.login ?? null,
    authorAvatarUrl: node.author?.avatarUrl ?? null,
    labels: node.labels?.nodes ?? [],
    checkState: normalizeCheckState(rollupState),
  };
}

async function fetchActiveActionRuns(
  owner: string,
  name: string,
  nowMs: number,
): Promise<{ available: boolean; runs: ActionRunItem[] }> {
  try {
    const res = await fetch(
      `https://api.github.com/repos/${owner}/${name}/actions/runs?per_page=20`,
      {
        headers: {
          Authorization: `Bearer ${GITHUB_TOKEN}`,
          Accept: "application/vnd.github+json",
          "X-GitHub-Api-Version": "2022-11-28",
        },
        signal: AbortSignal.timeout(10_000),
      },
    );
    if (!res.ok) {
      return { available: false, runs: [] };
    }
    const json = (await res.json()) as { workflow_runs?: RestWorkflowRun[] };
    const runs: ActionRunItem[] = (json.workflow_runs ?? [])
      .filter((r) => {
        const s = r.status ?? "";
        return s === "in_progress" || s === "queued" || s === "waiting" || s === "pending";
      })
      .map((r) => {
        const status = r.status ?? "in_progress";
        return {
          id: r.id,
          name: r.name ?? "Workflow",
          displayTitle: r.display_title ?? r.name ?? "Workflow run",
          headBranch: r.head_branch ?? "",
          headSha: r.head_sha.slice(0, 7),
          event: r.event,
          status,
          conclusion: r.conclusion,
          createdAt: r.created_at,
          updatedAt: r.updated_at,
          runStartedAt: r.run_started_at,
          durationSec: computeRunDurationSec(status, r.run_started_at, r.updated_at, nowMs),
          url: r.html_url,
          runNumber: r.run_number,
          actorLogin: r.actor?.login ?? null,
          actorAvatarUrl: r.actor?.avatar_url ?? null,
        };
      });
    return { available: true, runs };
  } catch {
    return { available: false, runs: [] };
  }
}

async function loadWorkboard(): Promise<ActivityPayload> {
  const now = new Date();
  const nowMs = now.getTime();
  const since = new Date(nowMs - (ACTIVITY_WINDOW_DAYS + 1) * 86_400_000).toISOString();
  const { owner, name } = parseRepoSlug();

  const gql = graphql.defaults({
    headers: {
      authorization: `bearer ${GITHUB_TOKEN}`,
    },
  });

  const [primary, actionsRes] = await Promise.all([
    gql<GqlWorkboardResponse>(QUERY_WORKBOARD, { owner, name, since }),
    fetchActiveActionRuns(owner, name, nowMs),
  ]);

  const repo = primary.repository;
  if (!repo) {
    throw new Error(`Repository ${owner}/${name} not found`);
  }

  const allCommitNodes: GqlCommitNode[] = [];
  const firstHistory = repo.defaultBranchRef?.target?.history;
  if (firstHistory) {
    allCommitNodes.push(...firstHistory.nodes);
    let hasNext = firstHistory.pageInfo.hasNextPage;
    let cursor = firstHistory.pageInfo.endCursor;
    let page = 1;
    while (hasNext && cursor && page < MAX_COMMIT_PAGES) {
      const next = await gql<GqlMoreCommitsResponse>(QUERY_MORE_COMMITS, {
        owner,
        name,
        since,
        after: cursor,
      });
      const hist = next.repository?.defaultBranchRef?.target?.history;
      if (!hist || hist.nodes.length === 0) break;
      allCommitNodes.push(...hist.nodes);
      hasNext = hist.pageInfo.hasNextPage;
      cursor = hist.pageInfo.endCursor;
      page += 1;
    }
  }

  const allCommits = allCommitNodes.map(mapCommitNode);
  const humanCommits = allCommits.filter((c) => !c.isBot);
  const botCommitCount = allCommits.length - humanCommits.length;

  const { daily, summary } = aggregateCommits(humanCommits, now, ACTIVITY_WINDOW_DAYS);
  const { daily: dailyAll, summary: summaryAll } = aggregateCommits(
    allCommits,
    now,
    ACTIVITY_WINDOW_DAYS,
  );

  const openPrs = repo.openPrs.nodes.map((n) => mapPrNode(n, "OPEN"));
  const mergedPrs = repo.mergedPrs.nodes.map((n) => mapPrNode(n, "MERGED"));

  const cutoff7d = nowMs - 7 * 86_400_000;
  const cutoff30d = nowMs - 30 * 86_400_000;
  const mergedLast7d = mergedPrs.filter((p) => p.mergedAt && Date.parse(p.mergedAt) >= cutoff7d).length;
  const mergedLast30d = mergedPrs.filter((p) => p.mergedAt && Date.parse(p.mergedAt) >= cutoff30d).length;
  const draftCount = openPrs.filter((p) => p.isDraft).length;

  return {
    repo: {
      nameWithOwner: repo.nameWithOwner,
      url: repo.url,
      defaultBranch: repo.defaultBranchRef?.name ?? "main",
      stars: repo.stargazerCount,
      openIssues: repo.openIssues.totalCount,
    },
    author: pickPrimaryAuthor(humanCommits),
    windowDays: ACTIVITY_WINDOW_DAYS,
    timezone: ACTIVITY_TIMEZONE,
    generatedAt: now.toISOString(),
    daily,
    dailyAll,
    summary,
    summaryAll,
    botCommitCount,
    commits: humanCommits.slice(0, RECENT_COMMITS_LIMIT),
    actions: summarizeActionRuns(actionsRes.runs, actionsRes.available),
    pullRequests: {
      openTotal: repo.openPrs.totalCount,
      readyCount: Math.max(0, repo.openPrs.totalCount - draftCount),
      draftCount,
      mergedLast7d,
      mergedLast30d,
      open: openPrs,
      recentMerged: mergedPrs.slice(0, 8),
    },
  };
}

function triggerFetch(): Promise<ActivityPayload> {
  inflight ??= loadWorkboard()
    .then((data) => {
      cachedPayload = { data, savedAt: Date.now() };
      return data;
    })
    .finally(() => {
      inflight = null;
    });
  return inflight;
}

function jsonResponse(data: ActivityPayload, cacheState: "HIT" | "STALE" | "MISS"): Response {
  return new Response(JSON.stringify(data), {
    status: 200,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": "public, max-age=300, stale-while-revalidate=600",
      "X-Workboard-Cache": cacheState,
    },
  });
}

export const GET: APIRoute = async ({ url }) => {
  if (!GITHUB_TOKEN) {
    return new Response(JSON.stringify({ error: "GITHUB_TOKEN is not configured" }), {
      status: 503,
      headers: { "Content-Type": "application/json; charset=utf-8" },
    });
  }

  const nowMs = Date.now();
  const wantsRefresh = url.searchParams.get("refresh") === "1";
  const allowBypass = wantsRefresh && nowMs - lastForceRefreshAt >= REFRESH_COOLDOWN_MS;

  if (!allowBypass && cachedPayload) {
    const age = nowMs - cachedPayload.savedAt;
    if (age <= FRESH_TTL_MS) {
      return jsonResponse(cachedPayload.data, "HIT");
    }
    if (age <= STALE_TTL_MS) {
      // 立即返回旧缓存，后台静默更新
      void triggerFetch().catch(() => {});
      return jsonResponse(cachedPayload.data, "STALE");
    }
  }

  try {
    const data = await triggerFetch();
    if (allowBypass) lastForceRefreshAt = Date.now();
    return jsonResponse(data, "MISS");
  } catch (err) {
    // 远端临时失败时若有旧缓存则优雅降级返回
    if (cachedPayload) {
      return jsonResponse(cachedPayload.data, "STALE");
    }
    const message = err instanceof Error ? err.message : "Failed to load GitHub activity";
    return new Response(JSON.stringify({ error: message }), {
      status: 502,
      headers: { "Content-Type": "application/json; charset=utf-8" },
    });
  }
};
