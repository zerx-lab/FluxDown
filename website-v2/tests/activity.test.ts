import { describe, expect, test } from "bun:test";
import {
  aggregateCommits,
  buildDateWindow,
  computeRunDurationSec,
  formatCompactNumber,
  formatDuration,
  isBotAuthor,
  pickPrimaryAuthor,
  summarizeActionRuns,
  toShanghaiDateKey,
  type ActionRunItem,
  type CommitEntry,
} from "@/lib/activity";

function makeCommit(partial: Partial<CommitEntry> & { committedDate: string }): CommitEntry {
  return {
    oid: "abcdef1234567890",
    shortOid: "abcdef1",
    headline: "feat: work",
    additions: 10,
    deletions: 2,
    changedFiles: 1,
    url: "https://github.com/zerx-lab/FluxDown/commit/abcdef1",
    authorLogin: "zerx",
    authorName: "zerx",
    authorAvatarUrl: null,
    isBot: false,
    ...partial,
  };
}

describe("activity date bucketing (Asia/Shanghai)", () => {
  test("converts UTC timestamps near midnight to Asia/Shanghai dates", () => {
    // 2026-12-10T16:30:00Z = 2026-12-11 00:30:00+08:00
    expect(toShanghaiDateKey("2026-12-10T16:30:00Z")).toBe("2026-12-11");
    // 2026-12-10T15:59:59Z = 2026-12-10 23:59:59+08:00
    expect(toShanghaiDateKey("2026-12-10T15:59:59Z")).toBe("2026-12-10");
  });

  test("builds continuous ascending window ending on today", () => {
    const now = new Date("2026-12-11T04:00:00Z"); // 12:00+08:00
    const window = buildDateWindow(now, 5);
    expect(window).toEqual([
      "2026-12-07",
      "2026-12-08",
      "2026-12-09",
      "2026-12-10",
      "2026-12-11",
    ]);
  });
});

describe("isBotAuthor", () => {
  test("detects common bots and leaves humans untouched", () => {
    expect(isBotAuthor("github-actions[bot]", "github-actions[bot]")).toBe(true);
    expect(isBotAuthor("dependabot[bot]", "Dependabot")).toBe(true);
    expect(isBotAuthor(null, "github-actions[bot]")).toBe(true);
    expect(isBotAuthor("zerx", "Zero")).toBe(false);
    expect(isBotAuthor("robot-lover", "Robot")).toBe(false);
  });
});

describe("aggregateCommits", () => {
  test("computes today, 7d, 30d totals, peakDay and streaks", () => {
    const now = new Date("2026-12-11T08:00:00Z"); // 2026-12-11 16:00+08:00
    const commits: CommitEntry[] = [
      // Today (Dec 11): 2 commits
      makeCommit({ committedDate: "2026-12-11T02:00:00Z", additions: 120, deletions: 30, changedFiles: 4 }),
      makeCommit({ committedDate: "2026-12-11T05:00:00Z", additions: 80, deletions: 10, changedFiles: 2 }),
      // Yesterday (Dec 10): 1 commit
      makeCommit({ committedDate: "2026-12-10T10:00:00Z", additions: 50, deletions: 5, changedFiles: 1 }),
      // Dec 09: 3 commits (peak)
      makeCommit({ committedDate: "2026-12-09T03:00:00Z", additions: 200, deletions: 100, changedFiles: 8 }),
      makeCommit({ committedDate: "2026-12-09T06:00:00Z", additions: 40, deletions: 20, changedFiles: 2 }),
      makeCommit({ committedDate: "2026-12-09T09:00:00Z", additions: 10, deletions: 5, changedFiles: 1 }),
      // Outside 7d (Dec 01)
      makeCommit({ committedDate: "2026-12-01T04:00:00Z", additions: 300, deletions: 50, changedFiles: 5 }),
      // Outside 30d (ignored)
      makeCommit({ committedDate: "2026-10-01T04:00:00Z", additions: 9999, deletions: 0, changedFiles: 99 }),
    ];

    const { daily, summary } = aggregateCommits(commits, now, 30);
    expect(daily).toHaveLength(30);
    expect(summary.today).toEqual({ commits: 2, additions: 200, deletions: 40, changedFiles: 6 });
    expect(summary.last7d).toEqual({
      commits: 6,
      additions: 500,
      deletions: 170,
      changedFiles: 18,
      activeDays: 3,
    });
    expect(summary.last30d).toEqual({
      commits: 7,
      additions: 800,
      deletions: 220,
      changedFiles: 23,
      activeDays: 4,
      netLines: 580,
    });
    expect(summary.currentStreak).toBe(3);
    expect(summary.longestStreak).toBe(3);
    expect(summary.peakDay).toEqual({ date: "2026-12-09", commits: 3, churn: 375 });
  });

  test("preserves active streak when today has no commits yet", () => {
    const now = new Date("2026-12-11T02:00:00Z"); // 2026-12-11 10:00+08:00
    const commits: CommitEntry[] = [
      makeCommit({ committedDate: "2026-12-10T04:00:00Z" }),
      makeCommit({ committedDate: "2026-12-09T04:00:00Z" }),
    ];
    const { summary } = aggregateCommits(commits, now, 10);
    expect(summary.today.commits).toBe(0);
    expect(summary.currentStreak).toBe(2);
  });
});

describe("pickPrimaryAuthor", () => {
  test("picks highest-volume author and computes share percentage", () => {
    const commits = [
      makeCommit({ committedDate: "2026-12-11T01:00:00Z", authorLogin: "alice", authorAvatarUrl: "https://a.png" }),
      makeCommit({ committedDate: "2026-12-11T02:00:00Z", authorLogin: "alice" }),
      makeCommit({ committedDate: "2026-12-11T03:00:00Z", authorLogin: "alice" }),
      makeCommit({ committedDate: "2026-12-11T04:00:00Z", authorLogin: "bob" }),
    ];
    expect(pickPrimaryAuthor(commits)).toEqual({
      login: "alice",
      avatarUrl: "https://a.png",
      url: "https://github.com/alice",
      commits30d: 3,
      sharePct: 75,
    });
  });
});

describe("summarizeActionRuns & duration helpers", () => {
  test("counts active/completed runs, pass rate, and deduplicates workflow heads", () => {
    const runs: ActionRunItem[] = [
      {
        id: 1,
        name: "CI",
        displayTitle: "feat: dashboard",
        headBranch: "main",
        headSha: "1111111",
        event: "push",
        status: "in_progress",
        conclusion: null,
        createdAt: "2026-12-11T05:00:00Z",
        updatedAt: "2026-12-11T05:02:00Z",
        runStartedAt: "2026-12-11T05:00:10Z",
        durationSec: 110,
        url: "https://github.com/zerx-lab/FluxDown/actions/runs/1",
        runNumber: 100,
        actorLogin: "zerx",
        actorAvatarUrl: null,
      },
      {
        id: 2,
        name: "CI",
        displayTitle: "fix: clippy",
        headBranch: "main",
        headSha: "2222222",
        event: "push",
        status: "completed",
        conclusion: "success",
        createdAt: "2026-12-11T04:00:00Z",
        updatedAt: "2026-12-11T04:05:00Z",
        runStartedAt: "2026-12-11T04:00:00Z",
        durationSec: 300,
        url: "https://github.com/zerx-lab/FluxDown/actions/runs/2",
        runNumber: 99,
        actorLogin: "zerx",
        actorAvatarUrl: null,
      },
      {
        id: 3,
        name: "Release",
        displayTitle: "v0.7.0",
        headBranch: "stable",
        headSha: "3333333",
        event: "push",
        status: "completed",
        conclusion: "failure",
        createdAt: "2026-12-10T04:00:00Z",
        updatedAt: "2026-12-10T04:10:00Z",
        runStartedAt: "2026-12-10T04:00:00Z",
        durationSec: 600,
        url: "https://github.com/zerx-lab/FluxDown/actions/runs/3",
        runNumber: 40,
        actorLogin: "zerx",
        actorAvatarUrl: null,
      },
    ];

    const summary = summarizeActionRuns(runs, true);
    expect(summary.inProgressCount).toBe(1);
    expect(summary.queuedCount).toBe(0);
    expect(summary.successCount).toBe(1);
    expect(summary.failureCount).toBe(1);
    expect(summary.successRate).toBe(50);
    expect(summary.workflows.map((w) => w.name)).toEqual(["CI", "Release"]);
    expect(summary.workflows[0]?.status).toBe("in_progress");
  });

  test("computes run duration and formats compact numbers", () => {
    const start = "2026-12-11T04:00:00Z";
    const end = "2026-12-11T04:03:25Z";
    expect(computeRunDurationSec("completed", start, end)).toBe(205);
    expect(formatCompactNumber(15400)).toBe("15.4k");
    expect(formatCompactNumber(1_250_000)).toBe("1.3M");
    expect(formatCompactNumber(842)).toBe("842");
    expect(formatDuration(null, "en-US")).toBe("—");
    expect(formatDuration(95, "en-US").length).toBeGreaterThan(0);
  });
});
