import { describe, expect, test } from "nsh/test";
import type { FakeHost } from "../../../../bridge/fake/host";
import { METHOD } from "../../../../shared/protocol";
import { openBrowser, RULES_FILE, stored, unavailable } from "../../__tests__/extensions";
import { COMMUNITY_RULES } from "../sync";

const rule = (tier: "community" | "plugin", name: string) => ({
  id: `${tier}.t.${name}`,
  version: 1,
  tier,
  stage: "response",
  match: { host: ["example.com"], ext: ["abc"] },
  action: { kind: "resource", type: "other" },
});

const pack = (tier: "community" | "plugin", sequence: number, ...names: string[]) => ({
  format: "fluxdown-sniff-pack",
  packId: tier,
  sequence,
  engine: 1,
  issuedAt: "2026-01-01T00:00:00Z",
  rules: names.map((name) => rule(tier, name)),
});

const revocations = (sequence: number, ...ruleIds: string[]) => ({
  format: "fluxdown-sniff-revocations",
  sequence,
  issuedAt: "2026-01-01T00:00:00Z",
  expiresAt: "2999-01-01T00:00:00Z",
  entries: ruleIds.map((ruleId) => ({ ruleId, versions: "*", action: "hard", reason: "bad" })),
});

const reply = (patch: { community?: unknown; revocations?: unknown }) => () => ({
  official: null,
  community: null,
  revocations: null,
  status: { lastFetchUnix: null, lastAttemptUnix: null, lastError: null, refreshing: false },
  ...patch,
});

const held = { [RULES_FILE]: JSON.stringify({ community: pack("community", 5, "a", "c"), revocations: revocations(1) }) };

/** 最后一次交给外壳的配置里的社区与插件规则 id。 */
function configured(fake: FakeHost): string[] {
  const text = fake.argsOf<{ sniffer: string }>("browser.configure").at(-1)?.sniffer;
  if (text === undefined) return [];
  const { packs } = JSON.parse(text) as { packs: { tier: string; pack: { rules: { id: string }[] } }[] };
  return packs.filter(({ tier }) => tier !== "official").flatMap(({ pack: source }) => source.rules.map(({ id }) => id));
}

describe("嗅探规则", () => {
  test("主机取不到时用已存的", async () => {
    const { app, fake } = await openBrowser({ files: held });
    await app.waitUntil(() => fake.argsOf("browser.configure").length > 0);
    expect(configured(fake)).toEqual(["community.t.a", "community.t.c"]);
  });

  test("序号倒退的包不收", async () => {
    let asked = 0;
    const { app, fake, files } = await openBrowser({
      files: held,
      before: (core) =>
        core.respond(METHOD.AGENT_SNIFF_RULES_QUERY, () => {
          asked += 1;
          return reply({ community: pack("community", 3, "old") })();
        }),
    });
    await app.waitUntil(() => asked > 0 && (stored(files, RULES_FILE)?.includes("fetchedAt") ?? false));
    expect(configured(fake)).toEqual(["community.t.a", "community.t.c"]);
    expect(stored(files, RULES_FILE)).not.toContain("community.t.old");
  });

  test("吊销的规则不再下发", async () => {
    const { app, fake } = await openBrowser({
      files: held,
      before: (core) => core.respond(METHOD.AGENT_SNIFF_RULES_QUERY, reply({ revocations: revocations(2, "community.t.a") })),
    });
    await app.waitUntil(() => configured(fake).join() === "community.t.c");
  });

  test("一层坏包不影响其余", async () => {
    const { app, fake } = await openBrowser({
      files: held,
      before: (core) => {
        core.respond(METHOD.AGENT_SNIFF_RULES_QUERY, reply({ community: { format: "nope" } }));
        core.respond(METHOD.DAEMON_PLUGIN_SNIFF_RULES, () => ({ sequence: 1, epoch: "e", pack: pack("plugin", 1, "p") }));
      },
    });
    await app.waitUntil(() => configured(fake).includes("plugin.t.p"));
    expect(configured(fake)).toEqual(["community.t.a", "community.t.c", "plugin.t.p"]);
  });

  test("关掉社区规则后不下发社区层", async () => {
    const { app, fake } = await openBrowser({
      files: held,
      prefs: { [COMMUNITY_RULES]: false },
      before: (core) =>
        core.respond(METHOD.DAEMON_PLUGIN_SNIFF_RULES, () => ({ sequence: 1, epoch: "e", pack: pack("plugin", 1, "p") })),
    });
    await app.waitUntil(() => configured(fake).includes("plugin.t.p"));
    expect(configured(fake)).toEqual(["plugin.t.p"]);
  });

  test("规则文件坏了照常打开网页", async () => {
    const { app, fake } = await openBrowser({
      files: { [RULES_FILE]: "{" },
      before: (core) => core.respond(METHOD.AGENT_SNIFF_RULES_QUERY, unavailable),
    });
    await app.waitUntil(() => fake.argsOf("browser.configure").length > 0);
    expect(configured(fake)).toEqual([]);
  });
});
