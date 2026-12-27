/**
 * GET /api/room —— 「开发者的房间」数据:公开主仓的 issue / PR / Actions / 提交 / 语言 / 版本 / 贡献者快照。
 *
 * - 仓库固定为 `MAIN_REPO`,不读 `GITHUB_REPO`:后者可被部署配置成私有仓,而这里会公开 issue 标题。
 * - 缓存分层:整份快照 90 秒内直接命中、1 小时内先返旧值再后台刷新;提交与贡献者变化慢,各自再长缓存。
 */
import type { APIRoute } from "astro";
import { GITHUB_TOKEN } from "astro:env/server";
import { createSwr } from "@/lib/api-cache";
import { MAIN_REPO, githubUrl } from "@/lib/ecosystem";
import { fetchActiveRuns, fetchRecentCommits, gql, rest } from "@/lib/github-repo";
import { issueKind, windowStart, type RoomIssue, type RoomPayload, type RoomPr } from "@/lib/room";

export const prerender = false;

const [owner, name] = MAIN_REPO.split("/");
const REPO = { owner, name };
const MINUTE = 60_000;
/** 打开的 issue 最多取 500 个:再多房间也放不下 */
const MAX_ISSUE_PAGES = 5;
const MAX_PEOPLE = 18;
/** 以普通用户身份提交的自动化账号,不上贡献者墙 */
const AUTOMATION: Record<string, true> = { roost: true, claude: true };

interface GqlIssue {
  number: number;
  title: string;
  createdAt: string;
  closedAt: string | null;
  comments: { totalCount: number };
  labels: { nodes: { name: string }[] } | null;
}

interface GqlPr {
  number: number;
  title: string;
  isDraft: boolean;
  createdAt: string;
  updatedAt: string;
  closedAt: string | null;
  additions: number;
  deletions: number;
  author: { login: string } | null;
}

interface IssuePage {
  totalCount: number;
  pageInfo: { hasNextPage: boolean; endCursor: string | null };
  nodes: GqlIssue[];
}

interface GqlRoom {
  repository: {
    stargazerCount: number;
    forkCount: number;
    watchers: { totalCount: number };
    languages: { totalSize: number; edges: { size: number; node: { name: string; color: string | null } }[] };
    releases: { nodes: { tagName: string; url: string; publishedAt: string | null; isDraft: boolean; isPrerelease: boolean }[] };
    closedIssues: IssuePage;
    openPrs: { totalCount: number; nodes: GqlPr[] };
    donePrs: { nodes: GqlPr[] };
  };
}

const ISSUE_FIELDS = `
  totalCount
  pageInfo { hasNextPage endCursor }
  nodes { number title createdAt closedAt comments { totalCount } labels(first: 12) { nodes { name } } }
`;
const PR_FIELDS = `number title isDraft createdAt updatedAt closedAt additions deletions author { login }`;

const QUERY_ROOM = `
  query Room($owner: String!, $name: String!, $since: DateTime!) {
    repository(owner: $owner, name: $name) {
      stargazerCount
      forkCount
      watchers { totalCount }
      languages(first: 8, orderBy: { field: SIZE, direction: DESC }) { totalSize edges { size node { name color } } }
      releases(first: 30, orderBy: { field: CREATED_AT, direction: DESC }) { nodes { tagName url publishedAt isDraft isPrerelease } }
      closedIssues: issues(states: [CLOSED], first: 100, filterBy: { since: $since }, orderBy: { field: UPDATED_AT, direction: DESC }) { ${ISSUE_FIELDS} }
      openPrs: pullRequests(states: [OPEN], first: 50, orderBy: { field: UPDATED_AT, direction: DESC }) { totalCount nodes { ${PR_FIELDS} } }
      donePrs: pullRequests(states: [MERGED, CLOSED], first: 60, orderBy: { field: UPDATED_AT, direction: DESC }) { nodes { ${PR_FIELDS} } }
    }
  }
`;

const QUERY_OPEN_ISSUES = `
  query OpenIssues($owner: String!, $name: String!, $after: String) {
    repository(owner: $owner, name: $name) {
      openIssues: issues(states: [OPEN], first: 100, after: $after, orderBy: { field: CREATED_AT, direction: DESC }) { ${ISSUE_FIELDS} }
    }
  }
`;

const readCommits = createSwr(() => fetchRecentCommits(REPO, false), { freshMs: 3 * MINUTE, staleMs: 60 * MINUTE });

const readPeople = createSwr(
  async () => {
    const people = await rest<{ login: string; avatar_url: string; type: string; contributions: number }[]>(
      `/repos/${owner}/${name}/contributors?per_page=50`,
    );
    return people
      .filter((p) => p.type === "User" && !/bot$/i.test(p.login) && !Object.hasOwn(AUTOMATION, p.login.toLowerCase()))
      .slice(0, MAX_PEOPLE)
      .map((p) => ({ login: p.login, avatarUrl: `${p.avatar_url}${p.avatar_url.includes("?") ? "&" : "?"}s=128`, commits: p.contributions }));
  },
  { freshMs: 6 * 60 * MINUTE, staleMs: 48 * 60 * MINUTE },
);

function mapIssue(issue: GqlIssue): RoomIssue {
  return {
    n: issue.number,
    title: issue.title,
    kind: issueKind((issue.labels?.nodes ?? []).map((label) => label.name)),
    comments: issue.comments.totalCount,
    openedAt: Date.parse(issue.createdAt),
    closedAt: issue.closedAt ? Date.parse(issue.closedAt) : null,
  };
}

function mapPr(pr: GqlPr): RoomPr {
  return {
    n: pr.number,
    title: pr.title,
    author: pr.author?.login ?? null,
    draft: pr.isDraft,
    lines: pr.additions + pr.deletions,
    openedAt: Date.parse(pr.createdAt),
    updatedAt: Date.parse(pr.updatedAt),
    closedAt: pr.closedAt ? Date.parse(pr.closedAt) : null,
  };
}

async function fetchOpenIssues(): Promise<{ total: number; nodes: GqlIssue[] }> {
  const nodes: GqlIssue[] = [];
  let total = 0;
  let after: string | null = null;
  for (let i = 0; i < MAX_ISSUE_PAGES; i++) {
    const data: { repository: { openIssues: IssuePage } } = await gql(QUERY_OPEN_ISSUES, { ...REPO, after });
    const page = data.repository.openIssues;
    total = page.totalCount;
    nodes.push(...page.nodes);
    after = page.pageInfo.endCursor;
    if (!page.pageInfo.hasNextPage || !after) break;
  }
  return { total, nodes };
}

async function loadRoom(): Promise<RoomPayload> {
  const now = Date.now();
  const start = windowStart(now);
  const [{ repository: repo }, open, runs, commits, people] = await Promise.all([
    gql<GqlRoom>(QUERY_ROOM, { ...REPO, since: new Date(start).toISOString() }),
    fetchOpenIssues(),
    fetchActiveRuns(REPO),
    readCommits(),
    readPeople(),
  ]);

  const human = commits.data.filter((commit) => !commit.isBot);
  const last = human[0];
  // 取最新稳定版;主仓也发组件版本(如 plugin-sdk-v*),只认 vX.Y.Z
  const release = repo.releases.nodes.find((r) => !r.isDraft && !r.isPrerelease && r.publishedAt && /^v\d+\.\d+\.\d+$/.test(r.tagName));
  return {
    generatedAt: now,
    repo: {
      name: MAIN_REPO,
      url: githubUrl(MAIN_REPO),
      stars: repo.stargazerCount,
      forks: repo.forkCount,
      watchers: repo.watchers.totalCount,
      openIssues: open.total,
      openPrs: repo.openPrs.totalCount,
    },
    issues: [...open.nodes, ...repo.closedIssues.nodes]
      .map(mapIssue)
      .filter((issue) => issue.closedAt === null || issue.closedAt >= start),
    prs: [...repo.openPrs.nodes, ...repo.donePrs.nodes].map(mapPr).filter((pr) => pr.closedAt === null || pr.closedAt >= start),
    runs: runs.map((run) => ({
      id: run.id,
      name: run.name ?? "Workflow",
      title: run.display_title ?? run.name ?? "",
      url: run.html_url,
      queued: run.status !== "in_progress",
      scheduled: run.event === "schedule",
    })),
    commits: human.map((commit) => Date.parse(commit.committedDate)).sort((a, b) => a - b),
    lastCommit: last ? { headline: last.headline, url: last.url, at: Date.parse(last.committedDate) } : null,
    languages: repo.languages.edges.map(({ size, node }) => ({
      name: node.name,
      color: node.color ?? "#8b8f98",
      share: size / repo.languages.totalSize,
    })),
    release: release ? { tag: release.tagName, url: release.url, at: Date.parse(release.publishedAt ?? "") } : null,
    contributors: people.data,
  };
}

const readRoom = createSwr(loadRoom, { freshMs: 90_000, staleMs: 60 * MINUTE });

const json = (body: unknown, status: number, headers: Record<string, string> = {}) =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json; charset=utf-8", ...headers } });

export const GET: APIRoute = async () => {
  if (!GITHUB_TOKEN) return json({ error: "GITHUB_TOKEN is not configured" }, 503);
  try {
    const { data, state } = await readRoom();
    return json(data, 200, { "Cache-Control": "public, max-age=30, stale-while-revalidate=120", "X-Room-Cache": state });
  } catch (error) {
    console.error("[room] failed to load", error);
    return json({ error: "Failed to load repository data" }, 502, { "Cache-Control": "no-store" });
  }
};
