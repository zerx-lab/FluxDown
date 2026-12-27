/** 把房间里的东西说成人话:引线标注、卡片与清单共用。 */
import type { CatDoing } from "./engine/cat";
import type { PlantState } from "./engine/watering";
import { timeAgo, intlLocale } from "@/components/community/shared";
import { room } from "@/i18n/messages/room";
import type { Lang } from "@/i18n/config";
import { coffeeCups, type RoomFrame, type RoomIssue, type RoomPayload, type RoomTarget } from "@/lib/room";

export type LegendKey = keyof (typeof room)["en"]["legend"];

export interface Description {
  code?: string;
  title: string;
  meta?: string;
  href?: string;
}

export interface Entry {
  key: string;
  code: string;
  title: string;
  href: string;
  target: RoomTarget | null;
}

const ago = (at: number, lang: Lang) => timeAgo(new Date(at).toISOString(), lang);

export const issueMeta = (issue: RoomIssue, lang: Lang) => room[lang].card.issue(ago(issue.openedAt, lang), issue.comments);

export function describeReason(frame: RoomFrame, data: RoomPayload, lang: Lang): string {
  const t = room[lang].reason;
  if (!frame.live) return t.replay(frame.commitsToday);
  switch (frame.mood) {
    case "building":
      return t.building(frame.runs.length);
    case "coding": {
      const last = data.lastCommit;
      // 判为写代码的原因可能是 PR 更新而非提交
      return last && frame.t - last.at < 5_400_000 ? t.coding(ago(last.at, lang)) : t.review;
    }
    default:
      return t[frame.mood];
  }
}

export function legendValue(key: LegendKey, data: RoomPayload, frame: RoomFrame, lang: Lang): string {
  const format = (n: number) => new Intl.NumberFormat(intlLocale(lang)).format(n);
  switch (key) {
    case "issues":
      return format(frame.issues.length);
    case "pr":
      return format(frame.prs.length);
    case "runs":
      return format(frame.runs.length);
    case "board":
      return format(frame.daily.reduce((sum, n) => sum + n, 0));
    case "cups":
      return format(coffeeCups(frame.commitsToday));
    case "bin":
      return format(frame.closed);
    case "people":
      return format(data.contributors.length);
    case "stars":
      return format(data.repo.stars);
    case "rain":
      return format(frame.issues.filter((issue) => issue.kind === "bug" && issue.openedAt > frame.t - 86_400_000).length);
    case "release":
      return data.release?.tag ?? "";
  }
}

export function inventory(key: LegendKey, data: RoomPayload, frame: RoomFrame): Entry[] {
  const { url } = data.repo;
  const issues = (list: readonly RoomIssue[]) =>
    [...list].sort((a, b) => b.n - a.n).map(({ n, title }): Entry => ({ key: `${n}`, code: `#${n}`, title, href: `${url}/issues/${n}`, target: { kind: "issue", n } }));
  switch (key) {
    case "issues":
      return issues(frame.issues);
    case "rain":
      return issues(frame.issues.filter((issue) => issue.kind === "bug" && issue.openedAt > frame.t - 86_400_000));
    case "pr":
      return frame.prs.map(({ n, title }) => ({ key: `${n}`, code: `#${n}`, title, href: `${url}/pull/${n}`, target: { kind: "pr", n } }));
    case "runs":
      return frame.runs.map((run) => ({ key: `${run.id}`, code: run.name, title: run.title, href: run.url, target: { kind: "runs" } }));
    case "people":
      return data.contributors.map(({ login, commits }, n) => ({ key: login, code: `${commits}`, title: login, href: `https://github.com/${encodeURIComponent(login)}`, target: { kind: "person", n } }));
    case "board":
      return [{ key, code: "", title: "", href: `${url}/graphs/commit-activity`, target: { kind: "board" } }];
    case "cups":
      return [{ key, code: "", title: "", href: `${url}/commits`, target: { kind: "cups" } }];
    case "bin":
      return [{ key, code: "", title: "", href: `${url}/issues?q=is%3Aissue+is%3Aclosed`, target: { kind: "bin" } }];
    case "stars":
      return [{ key, code: "", title: "", href: `${url}/stargazers`, target: { kind: "window" } }];
    case "release":
      return data.release ? [{ key, code: "", title: "", href: data.release.url, target: { kind: "release" } }] : [];
  }
}

/** 返回 null = 目标已经不在这一帧里。`now` 是他正在说的话、猫正在做的事、植物渴不渴与正在放的歌。 */
export function describe(target: RoomTarget, frame: RoomFrame, data: RoomPayload, lang: Lang, now: { line: string; cat: CatDoing; plant: PlantState; song: string | null }): Description | null {
  const t = room[lang];
  const { url } = data.repo;
  const format = (n: number) => new Intl.NumberFormat(intlLocale(lang)).format(n);
  switch (target.kind) {
    case "issue": {
      const issue = frame.issues.find(({ n }) => n === target.n);
      return issue ? { code: `#${issue.n}`, title: issue.title, meta: issueMeta(issue, lang), href: `${url}/issues/${issue.n}` } : null;
    }
    case "pr": {
      const pr = frame.prs.find(({ n }) => n === target.n);
      if (!pr) return null;
      const meta = t.card.pr(pr.author ?? "ghost", format(pr.lines));
      return { code: `#${pr.n}`, title: pr.title, meta: pr.draft ? `${t.card.draft} · ${meta}` : meta, href: `${url}/pull/${pr.n}` };
    }
    case "person": {
      const person = data.contributors[target.n];
      return person ? { title: person.login, meta: t.card.commits(format(person.commits)), href: `https://github.com/${encodeURIComponent(person.login)}` } : null;
    }
    case "dev":
      return { title: now.line || t.mood[frame.mood] };
    case "cat":
      return { title: t.cat[now.cat] };
    case "plant":
      return { title: t.plant[now.plant] };
    case "cups":
      return { title: t.coffee.invite };
    case "boombox":
      return { title: now.song ?? t.music.title };
    case "runs":
    case "board":
    case "bin":
    case "release": {
      const value = legendValue(target.kind, data, frame, lang);
      const [entry] = inventory(target.kind, data, frame);
      return { code: value, title: t.legend[target.kind].means, href: entry?.href ?? (target.kind === "runs" ? `${url}/actions` : url) };
    }
    default:
      return { title: t.things[target.kind] };
  }
}
