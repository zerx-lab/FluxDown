import { describe, expect, test } from "bun:test";
import official from "../../../fluxDown/rules/official.json";
import { compileConfig, type SnifferConfig } from "./config";

const SITE = "https://v.example.com/watch";

const rule = (id: string, tier: string, patch: Record<string, unknown> = {}) => ({
  id,
  version: 1,
  tier,
  stage: "response",
  priority: 90,
  match: { pageHost: ["example.com"], url: ["*://media.example.com/*"] },
  action: { kind: "resource", type: "video" },
  ...patch,
});

const pack = (packId: string, sequence: number, rules: unknown[]) => ({
  format: "fluxdown-sniff-pack",
  packId,
  sequence,
  engine: 1,
  issuedAt: "2026-12-01T00:00:00Z",
  expiresAt: "2999-01-01T00:00:00Z",
  rules,
});

const config = (patch: Partial<SnifferConfig> = {}): SnifferConfig => ({
  packs: [],
  revocations: null,
  communityEnabled: false,
  floatButton: false,
  ...patch,
});

const ids = (value: SnifferConfig | null, pages: string[] = []): string[] =>
  compileConfig(value, pages)
    .listRules()
    .filter((entry) => entry.status === "active")
    .map((entry) => entry.rule.id);

const bundled = ids(null);

describe("compileConfig", () => {
  test("坏配置退回随包规则", () => {
    for (const bad of [{}, { packs: 3 }, { packs: [null] }, { packs: [{ tier: "official", pack: "x" }] }, "x", 4]) {
      expect(ids(bad as unknown as SnifferConfig)).toEqual(bundled);
    }
  });

  test("格式不对的官方包不顶掉随包快照", () => {
    const broken = { ...pack("official", official.sequence + 1, []), engine: 99 };
    expect(ids(config({ packs: [{ tier: "official", pack: broken }] }))).toEqual(bundled);
  });

  test("更新的官方包替换快照，旧的不替换", () => {
    const next = (sequence: number) =>
      config({ packs: [{ tier: "official", pack: pack("official", sequence, [rule("official.example.new", "official")]) }] });
    expect(ids(next(official.sequence + 1))).toContain("official.example.new");
    expect(ids(next(official.sequence + 1))).not.toContain("official.douyin.title");
    expect(ids(next(official.sequence - 1))).toEqual(bundled);
  });

  test("吊销对随包规则生效", () => {
    const revocations = {
      format: "fluxdown-sniff-revocations",
      sequence: 1,
      issuedAt: "2026-12-01T00:00:00Z",
      expiresAt: "2999-01-01T00:00:00Z",
      entries: [null, { ruleId: "official.douyin.title", versions: "*", action: "hard" }],
    };
    expect(ids(config({ revocations }))).toEqual(bundled.filter((id) => id !== "official.douyin.title"));
  });

  test("关掉社区规则后整层不生效", () => {
    const packs = [{ tier: "community" as const, pack: pack("community", 1, [rule("community.a.video", "community")]) }];
    const revocations = {
      format: "fluxdown-sniff-revocations",
      sequence: 1,
      issuedAt: "2026-12-01T00:00:00Z",
      expiresAt: "2999-01-01T00:00:00Z",
      entries: [],
    };
    expect(ids(config({ packs, revocations, communityEnabled: true }))).toContain("community.a.video");
    expect(ids(config({ packs, revocations }))).not.toContain("community.a.video");
  });

  test("与本页无关的站点规则不编译，没有 pageHost 的照常", () => {
    const plugin = pack("plugin", 1, [
      rule("plugin.a.here", "plugin"),
      rule("plugin.a.there", "plugin", { match: { pageHost: ["other.test"], url: ["*://media.other.test/*"] } }),
      rule("plugin.a.any", "plugin", { match: { host: ["cdn.test"] } }),
    ]);
    const value = config({ packs: [{ tier: "plugin", pack: plugin }] });
    expect(ids(value, [SITE]).filter((id) => id.startsWith("plugin."))).toEqual(["plugin.a.here", "plugin.a.any"]);
    // 内嵌框架：最外层网页的规则也要留下。
    expect(ids(value, ["https://player.cdn.test/", "https://other.test/"])).toContain("plugin.a.there");
    expect(ids(value)).toContain("plugin.a.there");
  });
});
