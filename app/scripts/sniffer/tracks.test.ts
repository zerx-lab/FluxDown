import { describe, expect, test } from "bun:test";
import type { SourceBufferBinding } from "../../../fluxDown/page/bridge";
import type { DashManifest } from "../../../fluxDown/utils/dash-manifest";
import { TrackOwners, groupOf, manifestTracks, pairOf, tapUrls, type Seen } from "./tracks";

const binding = (kind: SourceBufferBinding["kind"], ...exact: string[]): SourceBufferBinding => ({
  sbId: 1,
  mime: `${kind}/mp4`,
  kind,
  exact,
  temporal: [],
});

const MB = 1024 * 1024;

function pair(bindings: SourceBufferBinding[], seen: Seen[] = [], owned: string[] = []) {
  const known = new Map(seen.map((item) => [item.url, item]));
  const found = pairOf({
    bindings,
    seen: (url) => known.get(url),
    key: (url) => url.replace(/[?&]sig=[^&]*/, ""),
    owned: (url) => owned.includes(url),
  });
  return found && [found.video.url, found.audio.url];
}

const V = "https://cdn.test/v.mp4";
const A = "https://cdn.test/a.mp4";

describe("MSE 配对", () => {
  test("一条整文件视频配一条整文件音频，签名轮换算同一个", () => {
    expect(pair([binding("video", V), binding("audio", A)])).toEqual([V, A]);
    expect(pair([binding("video", `${V}?sig=1`, `${V}?sig=2`), binding("audio", A)])).toEqual([`${V}?sig=2`, A]);
  });

  test("分片流不配：多个地址、初始化段、分片扩展名", () => {
    const segments = [1, 2, 3].map((n) => `https://cdn.test/v/seg-${n}.m4s`);
    expect(pair([binding("video", ...segments), binding("audio", A)])).toBeNull();
    const init = "https://cdn.test/v/init.mp4";
    expect(pair([binding("video", init), binding("audio", A)], [{ url: init, size: 900 }])).toBeNull();
    expect(pair([binding("video", segments[0]), binding("audio", segments[1])])).toBeNull();
    expect(pair([binding("video", segments[0]), binding("audio", segments[1])], [{ url: segments[0], size: 3 * MB }])).toBeNull();
  });

  test("大的整文件 m4s 带着它的小音轨", () => {
    const video = "https://cdn.test/c/30080.m4s";
    const audio = "https://cdn.test/c/30216.m4s";
    expect(pair([binding("video", video), binding("audio", audio)], [{ url: video, size: 40 * MB }, { url: audio, size: 2 * MB }])).toEqual([video, audio]);
  });

  test("归属清单、缺一边、合流地址都不配", () => {
    expect(pair([binding("video", V), binding("audio", A)], [], [A])).toBeNull();
    expect(pair([binding("video", V), binding("unknown", A)])).toBeNull();
    expect(pair([binding("video", V), binding("audio", V)])).toBeNull();
  });
});

describe("下载按钮的地址", () => {
  const owner = (url: string) => (url.startsWith("https://cdn.test/hls/") ? "https://cdn.test/hls/index.m3u8" : null);

  test("直接播放就是它", () => {
    expect(tapUrls(V, [binding("audio", A)], owner)).toEqual([V]);
  });

  test("MSE：视频在前，分片换成播放列表，认不出的分片不给", () => {
    expect(tapUrls("", [binding("audio", A), binding("video", "https://cdn.test/hls/1.ts", "https://cdn.test/hls/2.ts")], owner)).toEqual([
      "https://cdn.test/hls/index.m3u8",
      A,
    ]);
    expect(tapUrls("blob:x", [binding("video", "https://other.test/1.ts")], owner)).toEqual([]);
  });

  test("至多 8 个，最近追加的优先", () => {
    const many = Array.from({ length: 20 }, (_, n) => `https://cdn.test/${n}.mp4`);
    const urls = tapUrls("", [binding("video", ...many)], () => null);
    expect(urls).toHaveLength(8);
    expect(urls[0]).toBe("https://cdn.test/19.mp4");
  });
});

describe("组名与归属", () => {
  test("通用文件名的两个视频不同组；具体文件名换签名与 CDN 仍同组", () => {
    expect(groupOf("https://cdn.test/101/audio/audio.mp4")).not.toBe(groupOf("https://cdn.test/102/audio/audio.mp4"));
    expect(groupOf("https://cdn.test/101/en/1080p.mp4")).not.toBe(groupOf("https://cdn.test/102/en/1080p.mp4"));
    expect(groupOf("https://x.test/videoplayback?id=1&sig=a")).not.toBe(groupOf("https://x.test/videoplayback?id=2&sig=a"));
    expect(groupOf("https://x.test/videoplayback?id=1&sig=a")).toBe(groupOf("https://x.test/videoplayback?id=1&sig=b"));
    expect(groupOf("https://a.cdn.test/c9/c9-30280.m4s?sig=1")).toBe(groupOf("https://b.other.test/v1/c9/c9-30280.m4s?sig=2"));
    const long = (id: number) => `https://cdn.test/${"deep/".repeat(40)}${id}/audio.mp4`;
    expect(groupOf(long(1)).length).toBeLessThanOrEqual(128);
    expect(groupOf(long(1))).not.toBe(groupOf(long(2)));
    expect(groupOf(long(1))).toBe(groupOf(long(1)));
  });

  const track = (url: string, height: number, codecs: string, bandwidth: number) => ({ url, height, width: height * 2, codecs, bandwidth });
  const at = (name: string) => `https://a.cdn.test/c7/c7-${name}.m4s?sig=1`;
  const manifest: DashManifest = {
    video: [track(at("avc1080"), 1080, "avc1.64", 900), track(at("hev1080"), 1080, "hev1.1", 600), track(at("avc720"), 720, "avc1.64", 500)],
    audio: [
      { url: at("a192"), bandwidth: 192 },
      { url: at("a64"), bandwidth: 64 },
    ],
  };

  test("没选中的编码与音轨也归这个视频，签名和 CDN 主机变了照样认出", () => {
    const [message] = manifestTracks(manifest, "https://api.test/playurl");
    const owned = new TrackOwners();
    owned.add(message.members ?? []);
    const other = "https://b.mirror.test/x/c7/c7-hev1080.m4s?sig=9";
    const quiet = "https://b.mirror.test/x/c7/c7-a64.m4s?sig=9";
    expect([owned.of(other), owned.of(quiet)]).toEqual([at("avc1080"), at("a192")]);
    expect(owned.listed({ url: other })).toBe(false);
    expect(owned.listed({ url: "https://a.cdn.test/c8/c8-hev1080.m4s" })).toBe(true);
    // 归属的地址不再进配对。
    expect(
      pairOf({ bindings: [binding("video", other), binding("audio", quiet)], seen: (url) => ({ url, size: 40 * MB }), key: (url) => url, owned: (url) => owned.of(url) !== undefined }),
    ).toBeNull();
    // 下载按钮给出这一组上报过的地址。
    expect(tapUrls("", [binding("audio", quiet), binding("video", other)], (url) => owned.of(url) ?? null)).toEqual([at("avc1080"), at("a192")]);
  });
});
