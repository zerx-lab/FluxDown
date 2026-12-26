/**
 * 「开发者的房间」数据契约与纯逻辑(服务端 `/api/room`、React 岛、3D 场景共用)。
 *
 * 房间是仓库快照的纯函数:`roomAt(payload, t)` 给出任意时刻的一帧,实时画面与 30 天回放走同一条路径。
 * 时间一律用毫秒时间戳;「今天」「几点」按北京时间(UTC+8,无夏令时)计算,与工作看板口径一致。
 */
import { ACTIVITY_WINDOW_DAYS } from "@/lib/activity";

export const ROOM_WINDOW_DAYS = ACTIVITY_WINDOW_DAYS;

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const BEIJING_OFFSET = 8 * HOUR;
/** 提交 / PR 动静之后多久内仍算「正在写代码」。 */
const ACTIVE_FOR = 1.5 * HOUR;
/** 回放时把一次提交往前摊开的时长:提交落库之前他显然已经在写了。 */
const LEAD_UP = HOUR;

export type IssueKind = "bug" | "idea" | "other";

export interface RoomIssue {
  n: number;
  title: string;
  kind: IssueKind;
  comments: number;
  openedAt: number;
  closedAt: number | null;
}

export interface RoomPr {
  n: number;
  title: string;
  author: string | null;
  draft: boolean;
  /** 增删行数之和 */
  lines: number;
  openedAt: number;
  updatedAt: number;
  /** 合入或关闭时刻 */
  closedAt: number | null;
}

export interface RoomRun {
  id: number;
  name: string;
  title: string;
  url: string;
  queued: boolean;
  /** 定时任务触发:机器在干活,人不一定醒着 */
  scheduled: boolean;
}

export interface RoomPayload {
  generatedAt: number;
  repo: {
    name: string;
    url: string;
    stars: number;
    forks: number;
    watchers: number;
    openIssues: number;
    openPrs: number;
  };
  issues: RoomIssue[];
  prs: RoomPr[];
  runs: RoomRun[];
  /** 窗口内人类提交时刻,升序 */
  commits: number[];
  lastCommit: { headline: string; url: string; at: number } | null;
  languages: { name: string; color: string; share: number }[];
  release: { tag: string; url: string; at: number } | null;
  contributors: { login: string; avatarUrl: string; commits: number }[];
}

export type Mood = "building" | "coding" | "phone" | "sleeping";

export interface RoomFrame {
  t: number;
  live: boolean;
  /** 北京时间小时(含小数) */
  hour: number;
  mood: Mood;
  /** 该时刻处于打开状态的 issue / PR */
  issues: RoomIssue[];
  prs: RoomPr[];
  /** 仅实时帧有值:历史 Actions 不拉取 */
  runs: RoomRun[];
  commitsToday: number;
  /** 窗口内逐日提交数;回放时未到的日子为 0 */
  daily: number[];
  /** `daily` 里「今天」的下标 */
  dayIndex: number;
  /** 窗口开始到该时刻关闭的 issue 数 */
  closed: number;
}

/** 房间里能指、能点的东西;`person` 的 n 是贡献者下标。 */
export type RoomTarget =
  | { kind: "issue" | "pr" | "person"; n: number }
  | { kind: "dev" | "cat" | "runs" | "cups" | "board" | "bin" | "release" | "window" | "clock" | "desk" | "lamp" | "pendant" | "strip" | "curtain" | "plant" | "boombox" };

export type RoomTargetKind = RoomTarget["kind"];

const BUG_LABEL = /^bug$/i;
const IDEA_LABEL = /^(enhancement|feat|feature|proposal|roadmap)$/i;

export function issueKind(labels: readonly string[]): IssueKind {
  if (labels.some((label) => BUG_LABEL.test(label))) return "bug";
  return labels.some((label) => IDEA_LABEL.test(label)) ? "idea" : "other";
}

export function beijingHour(t: number): number {
  return (((t + BEIJING_OFFSET) % DAY) + DAY) % DAY / HOUR;
}

const beijingDay = (t: number) => Math.floor((t + BEIJING_OFFSET) / DAY);

/** 回放窗口起点:今天往前数 `ROOM_WINDOW_DAYS` 天的零点(含今天)。 */
export function windowStart(now: number): number {
  return (beijingDay(now) - ROOM_WINDOW_DAYS + 1) * DAY - BEIJING_OFFSET;
}

const isOpenAt = (item: { openedAt: number; closedAt: number | null }, t: number) =>
  item.openedAt <= t && (item.closedAt === null || item.closedAt > t);

/** 深夜没动静就是睡了,其余时间没动静就是在玩手机。 */
function idleMood(t: number): Mood {
  const hour = beijingHour(t);
  return hour >= 1 && hour < 9 ? "sleeping" : "phone";
}

/** `t` 早于快照生成时刻即为回放帧。 */
export function roomAt(data: RoomPayload, t: number, live: boolean): RoomFrame {
  const firstDay = beijingDay(windowStart(data.generatedAt));
  const dayIndex = Math.min(ROOM_WINDOW_DAYS - 1, Math.max(0, beijingDay(t) - firstDay));
  const daily = new Array<number>(ROOM_WINDOW_DAYS).fill(0);
  const until = live ? 0 : LEAD_UP;
  let active = false;
  for (const at of data.commits) {
    if (at > t - ACTIVE_FOR && at <= t + until) active = true;
    const index = beijingDay(at) - firstDay;
    if (at <= t && index >= 0 && index < ROOM_WINDOW_DAYS) daily[index] += 1;
  }

  const prs = data.prs.filter((pr) => isOpenAt(pr, t));
  if (live) active ||= prs.some((pr) => pr.updatedAt > t - ACTIVE_FOR);
  const runs = live ? data.runs : [];
  const mood: Mood = runs.some((run) => !run.scheduled) ? "building" : active ? "coding" : idleMood(t);

  const start = windowStart(data.generatedAt);
  return {
    t,
    live,
    hour: beijingHour(t),
    mood,
    issues: data.issues.filter((issue) => isOpenAt(issue, t)),
    prs,
    runs,
    commitsToday: daily[dayIndex],
    daily,
    dayIndex,
    closed: data.issues.filter((i) => i.closedAt !== null && i.closedAt >= start && i.closedAt <= t).length,
  };
}

/** 桌上的咖啡杯:每 5 次提交一杯,最多 6 杯。 */
export function coffeeCups(commitsToday: number): number {
  return Math.min(6, Math.ceil(commitsToday / 5));
}

/** 窗外的雨量 0..1:过去 24 小时新报的 bug,没有就不下雨,十个就是大雨。 */
export function rainfall(frame: RoomFrame): number {
  const fresh = frame.issues.filter((issue) => issue.kind === "bug" && issue.openedAt > frame.t - DAY).length;
  return fresh === 0 ? 0 : Math.min(1, 0.25 + fresh * 0.075);
}
