/**
 * 服务端 GitHub 读取:`/api/activity` 与 `/api/room` 共用的 GraphQL 客户端、提交窗口与运行中的 Actions。
 */
import { graphql } from "@octokit/graphql";
import { GITHUB_TOKEN } from "astro:env/server";
import { ACTIVITY_WINDOW_DAYS, isBotAuthor, type CommitEntry } from "@/lib/activity";

export interface RepoSlug {
  owner: string;
  name: string;
}

export const gql = graphql.defaults({ headers: { authorization: `bearer ${GITHUB_TOKEN}` } });

/** GitHub REST GET;非 2xx 抛错。 */
export async function rest<T>(path: string): Promise<T> {
  const res = await fetch(`https://api.github.com${path}`, {
    headers: {
      Authorization: `Bearer ${GITHUB_TOKEN}`,
      Accept: "application/vnd.github+json",
      "X-GitHub-Api-Version": "2022-11-28",
    },
    signal: AbortSignal.timeout(10_000),
  });
  if (!res.ok) throw new Error(`GitHub ${path}: HTTP ${res.status}`);
  return (await res.json()) as T;
}

// ── 默认分支近 30 天提交 ──

interface GqlCommitNode {
  oid: string;
  abbreviatedOid: string;
  messageHeadline: string;
  committedDate: string;
  /** 未请求增删统计时缺省 */
  additions?: number;
  deletions?: number;
  changedFilesIfAvailable?: number | null;
  url: string;
  author: {
    name: string | null;
    user: { login: string; avatarUrl: string } | null;
  } | null;
}

interface GqlCommitsResponse {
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

const QUERY_COMMITS = `
  query RecentCommits($owner: String!, $name: String!, $since: GitTimestamp!, $until: GitTimestamp!, $after: String, $stats: Boolean!) {
    repository(owner: $owner, name: $name) {
      defaultBranchRef {
        target {
          ... on Commit {
            history(first: 100, since: $since, until: $until, after: $after) {
              pageInfo {
                hasNextPage
                endCursor
              }
              nodes {
                oid
                abbreviatedOid
                messageHeadline
                committedDate
                additions @include(if: $stats)
                deletions @include(if: $stats)
                changedFilesIfAvailable @include(if: $stats)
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

/** 窗口切成几段并行拉取(分页游标只能串行,整窗要翻近十页) */
const COMMIT_SLICES = 6;
/** 每段最多 4 页(400 条) */
const MAX_PAGES_PER_SLICE = 4;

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

/**
 * 默认分支近 30 天全部提交(含机器人),新的在前。
 * `stats` 为 false 时不取增删行数(恒为 0):GitHub 逐条现算 diff,是这个查询慢的主因。
 */
export async function fetchRecentCommits(repo: RepoSlug, stats: boolean, nowMs = Date.now()): Promise<CommitEntry[]> {
  const span = ((ACTIVITY_WINDOW_DAYS + 1) * 86_400_000) / COMMIT_SLICES;
  const slices = await Promise.all(
    Array.from({ length: COMMIT_SLICES }, async (_, i) => {
      const nodes: GqlCommitNode[] = [];
      const range = { since: new Date(nowMs - (i + 1) * span).toISOString(), until: new Date(nowMs - i * span).toISOString() };
      let after: string | null = null;
      for (let page = 0; page < MAX_PAGES_PER_SLICE; page++) {
        const data: GqlCommitsResponse = await gql<GqlCommitsResponse>(QUERY_COMMITS, { ...repo, ...range, after, stats });
        const history = data.repository?.defaultBranchRef?.target.history;
        if (!history) break;
        nodes.push(...history.nodes);
        after = history.pageInfo.endCursor;
        if (!history.pageInfo.hasNextPage || !after) break;
      }
      return nodes;
    }),
  );
  // 段边界两端都是闭区间,恰好落在边界上的提交会出现两次
  const unique = new Map(slices.flat().map((node) => [node.oid, node]));
  return [...unique.values()].map(mapCommitNode);
}

// ── 运行中的 Actions ──

export interface RestWorkflowRun {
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

const ACTIVE_STATUS: Record<string, true> = { in_progress: true, queued: true, waiting: true, pending: true };

/** 正在运行或排队的工作流;已完成的(含失败)不返回。 */
export async function fetchActiveRuns({ owner, name }: RepoSlug): Promise<RestWorkflowRun[]> {
  const data = await rest<{ workflow_runs?: RestWorkflowRun[] }>(`/repos/${owner}/${name}/actions/runs?per_page=20`);
  return (data.workflow_runs ?? []).filter((run) => Object.hasOwn(ACTIVE_STATUS, run.status ?? ""));
}
