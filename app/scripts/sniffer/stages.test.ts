import { describe, expect, test } from "bun:test";
import official from "../../../fluxDown/rules/official.json";
import { compileConfig } from "./config";
import { bodyMessages, domMessages, manifestMessages, matchPageUrl, responseMessage, type StageMessage } from "./stages";

const SITE = "https://v.example.com/watch";
const page = { pageHost: ["example.com"] };

const site = (id: string, stage: string, action: Record<string, unknown>, match: Record<string, unknown> = page) => ({
  id: `official.example.${id}`,
  version: 1,
  tier: "official",
  stage,
  match,
  action,
});

const rules = compileConfig(
  {
    packs: [
      {
        tier: "official",
        pack: {
          format: "fluxdown-sniff-pack",
          packId: "official",
          sequence: official.sequence + 1,
          engine: 1,
          issuedAt: "2026-12-01T00:00:00Z",
          rules: [
            site("ignore", "response", { kind: "ignore" }, { url: ["*://ads.example.com/*"] }),
            site("stream", "response", { kind: "resource", type: "video" }, { url: ["*://media.example.com/play*"] }),
            site("sound", "track", { kind: "track", pattern: "-(a|v)\\.", group: 1, audio: ["a"], video: ["v"], fallback: "none" }, { url: ["*://media.example.com/*"] }),
            site(
              "extract",
              "body",
              { kind: "extract", each: "list", fields: { u: "url", q: "quality", n: "name" }, emit: { mode: "resource", url: "${u}", filename: "${n}", quality: "${q}", type: "video" } },
              { url: ["*://api.example.com/list*"] },
            ),
            site("manifest", "body", { kind: "manifest", path: "data.play" }, { url: ["*://api.example.com/play*"] }),
            site("feed-video", "body", { kind: "extract", each: "feed", fields: { u: "video" }, emit: { mode: "resource", url: "${u}", type: "video" } }, { url: ["*://api.example.com/feed*"] }),
            site("feed-sound", "body", { kind: "extract", each: "feed", fields: { u: "audio" }, emit: { mode: "resource", url: "${u}", type: "audio" } }, { url: ["*://api.example.com/feed*"] }),
            site("feed-dub", "body", { kind: "extract", each: "feed", fields: { u: "dub" }, emit: { mode: "resource", url: "${u}", type: "audio" } }, { url: ["*://api.example.com/feed*"] }),
            site("dom", "dom", { kind: "dom", selector: "[data-video]", attr: "data-video", emit: { mode: "resource", url: "${value}", filename: "${text}", type: "video" } }),
          ],
        },
      },
    ],
    revocations: null,
    communityEnabled: false,
    floatButton: false,
  },
  [SITE],
);

/** 只在脚本里用的归属表不算进消息。 */
const wire = (messages: StageMessage[]) => messages.map((message) => ({ ...message, members: undefined }));

const track = (url: string, patch: Record<string, unknown>) => ({ url, ...patch });
const dash = {
  video: [
    track("https://cdn.example.com/c1/c1-30080.m4s", { width: 1920, height: 1080, bandwidth: 900, mimeType: "video/mp4" }),
    track("https://cdn.example.com/c1/c1-30064.m4s", { width: 1280, height: 720, bandwidth: 500, mimeType: "video/mp4" }),
  ],
  audio: [
    track("https://cdn.example.com/c1/c1-30216.m4s", { bandwidth: 64, mimeType: "audio/mp4" }),
    track("https://cdn.example.com/c1/c1-30280.m4s", { bandwidth: 192, mimeType: "audio/mp4" }),
  ],
};

describe("response 阶段", () => {
  test("规则忽略的不报，规则认定的带 rule", () => {
    expect(responseMessage(rules, "https://ads.example.com/x.mp4", "video/mp4", 1, SITE)).toBeNull();
    expect(responseMessage(rules, "https://media.example.com/play?id=1", "application/octet-stream", 9, SITE)).toMatchObject({ rule: true, size: 9 });
    expect(responseMessage(rules, "https://other.test/a.mp4", "video/mp4", 9, SITE)).not.toHaveProperty("rule");
    expect(responseMessage(rules, "blob:https://v.example.com/1", "video/mp4", 1, SITE)).toBeNull();
  });

  test("track 规则认出的音轨按音频报", () => {
    expect(responseMessage(rules, "https://media.example.com/x-a.mp4", "video/mp4", 1, SITE)?.mime).toBe("audio/mp4");
    expect(responseMessage(rules, "https://media.example.com/x-v.mp4", "video/mp4", 1, SITE)?.mime).toBe("video/mp4");
  });
});

describe("body 阶段", () => {
  test("extract 规则给出名字；不同元素的音频与视频不配", () => {
    const list = (items: unknown[]) => JSON.stringify({ list: items });
    expect(bodyMessages(rules, "https://api.example.com/list?p=1", list([{ url: "https://x.test/get?id=2", quality: "720p", name: "片" }]), SITE)).toEqual([
      { t: "resource", url: "https://x.test/get?id=2", mime: "video/mp4", title: "片", rule: true },
    ]);
    const mixed = bodyMessages(
      rules,
      "https://api.example.com/list",
      list([
        { url: "https://media.example.com/m-v.mp4", name: "a" },
        { url: "https://media.example.com/n-a.mp4", name: "b" },
      ]),
      SITE,
    );
    expect(mixed.map((message) => message.t)).toEqual(["resource", "resource"]);
  });

  test("一个元素内的音视频配对，各配各的；几条音轨分不清时单列", () => {
    const media = (name: string) => `https://media.example.com/${name}.mp4`;
    const messages = bodyMessages(
      rules,
      "https://api.example.com/feed",
      JSON.stringify({
        feed: [
          { video: media("1/v"), audio: media("1/a") },
          { video: media("2/v"), audio: media("2/a") },
          { video: media("3/v"), audio: media("3/a"), dub: media("3/d") },
          { video: media("4/v") },
        ],
      }),
      SITE,
    );
    expect(wire(messages).map((message) => (message.t === "tracks" ? message.items.map((item) => [item.url, item.audioUrl]) : message.t === "resource" && message.url))).toEqual([
      [[media("1/v"), media("1/a")]],
      [[media("2/v"), media("2/a")]],
      media("3/v"),
      media("3/a"),
      media("3/d"),
      media("4/v"),
    ]);
  });

  test("dom 规则的整批命中不配对", () => {
    const hits = ["https://media.example.com/x-v.mp4", "https://media.example.com/y-a.mp4"].map((value) => ({ ruleId: "official.example.dom", value, text: "" }));
    expect(domMessages(rules, rules.domRules(SITE), hits, SITE).map((message) => message.t)).toEqual(["resource", "resource"]);
  });

  test("manifest 规则取出的 DASH 拆成画质，配码率最高的音轨", () => {
    const [message] = bodyMessages(rules, "https://api.example.com/play", JSON.stringify({ data: { play: dash } }), SITE);
    expect(message).toMatchObject({ t: "tracks" });
    expect(message.t === "tracks" && message.items.map((item) => [item.height, item.audioUrl])).toEqual([
      [1080, "https://cdn.example.com/c1/c1-30280.m4s"],
      [720, "https://cdn.example.com/c1/c1-30280.m4s"],
    ]);
  });

  test("不是 JSON 或与规则无关的正文没有结果", () => {
    expect(bodyMessages(rules, "https://api.example.com/list", "<html>", SITE)).toEqual([]);
    expect(bodyMessages(rules, "https://api.other.test/list", "{}", SITE)).toEqual([]);
  });
});

describe("dom 阶段", () => {
  test("按规则模板渲染命中", () => {
    const hits = [{ ruleId: "official.example.dom", value: "https://x.test/v.mp4", text: "标题" }];
    expect(domMessages(rules, rules.domRules(SITE), hits, SITE)).toEqual([
      { t: "resource", url: "https://x.test/v.mp4", mime: undefined, title: "标题", rule: true },
    ]);
    expect(rules.domRules("https://other.test/")).toEqual([]);
  });
});

describe("钩子认出的 DASH", () => {
  test("有清单地址的交给引擎，接口里的拆轨", () => {
    expect(manifestMessages(rules, dash, "https://cdn.example.com/v/a.mpd", SITE)).toMatchObject([
      { t: "dash", url: "https://cdn.example.com/v/a.mpd", segmentDirs: ["https://cdn.example.com/c1/"], height: 1080 },
    ]);
    expect(manifestMessages(rules, dash, "https://api.example.com/x/playurl", SITE)).toMatchObject([{ t: "tracks" }]);
    expect(manifestMessages(rules, { video: "x" }, "https://api.example.com/x", SITE)).toEqual([]);
  });

  test("受保护与只有声音的清单", () => {
    const drm = { video: dash.video.map((item) => ({ ...item, protected: true })), audio: dash.audio };
    const [locked] = manifestMessages(rules, drm, "https://api.example.com/p", SITE);
    expect(locked.t === "tracks" && locked.items.every((item) => item.protected)).toBe(true);
    const [sound] = manifestMessages(rules, { video: [], audio: dash.audio }, "https://api.example.com/p", SITE);
    expect(sound.t === "tracks" && sound.items).toEqual([expect.objectContaining({ kind: "audio", url: dash.audio[0].url })]);
  });
});

test("内嵌框架按最外层网页匹配规则", () => {
  const frame = { href: "https://player.test/e", ancestorOrigins: ["https://mid.test", "https://top.test"] };
  expect(matchPageUrl(false, frame as unknown as Location, "")).toBe("https://top.test/");
  const bare = { href: "https://player.test/e" } as unknown as Location;
  expect(matchPageUrl(false, bare, "https://ref.test/a")).toBe("https://ref.test/a");
  expect(matchPageUrl(true, bare, "https://ref.test/a")).toBe("https://player.test/e");
});
