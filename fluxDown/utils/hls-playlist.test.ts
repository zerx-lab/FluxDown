import { describe, expect, test } from "bun:test";
import { normalizeHlsPlaylist, parseHlsPlaylist, parseHlsResponse } from "./hls-playlist";
import { hlsSegmentKeys } from "./hls-ownership";
import { segmentChars } from "./hls-segments";

const MASTER = `#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aac",NAME="en",URI="audio/en.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,AUDIO="aac"
url_0/720p.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,AUDIO="aac"
https://cdn2.example.com/x/url_8/1080p.m3u8
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=90000,URI="iframe/index.m3u8"
`;

const MEDIA = `#EXTM3U
#EXT-X-TARGETDURATION:10
#EXT-X-MAP:URI="init/init.mp4"
#EXTINF:10.0,
url_462/seg_1.ts
#EXTINF:10.0,
url_463/seg_2.ts
#EXTINF:10.0,
https://edge.example.com/abs/seg_3.ts?token=1
#EXT-X-ENDLIST
`;

describe("parseHlsPlaylist", () => {
  test("无后缀的正文需要 HLS 结构和有效引用，普通 M3U 或残缺清单不足以确认", () => {
    const url = "https://cdn.example.com/encfile?sign=a%2Fb";
    const sniff = (text: string) => parseHlsResponse(text, url, "application/octet-stream");
    for (const text of [
      "#EXTM3U\n", "#EXTM3U\n#EXTINF:223,Example Song\nsong.mp3\n",
      "#EXTM3U\n#EXTINF:-1,Station\nhttps://radio.example/live\n",
      "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000\n",
      "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\ndata:invalid\n",
      "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MAP:URI=\"init.mp4\"\n",
      "#EXTM3U\n#EXT-X-VERSION:3\nsong.mp3\n",
    ]) expect(sniff(text)).toBeNull();
    expect(sniff(MASTER)?.variants).toHaveLength(2);
    expect(sniff(MEDIA)?.segmentDirs).toContain("https://cdn.example.com/init/");
    expect(sniff("#EXTM3U\n#EXTINF:6,\nseg.ts\n#EXT-X-ENDLIST\n")).not.toBeNull();
  });

  test("主播放列表：子列表含各档视频、独立音轨与 I 帧列表，全部绝对化", () => {
    const info = parseHlsPlaylist(MASTER, "https://cdn.example.com/x/master.m3u8");
    expect(info?.children).toEqual([
      "https://cdn.example.com/x/audio/en.m3u8",
      "https://cdn.example.com/x/url_0/720p.m3u8",
      "https://cdn2.example.com/x/url_8/1080p.m3u8",
      "https://cdn.example.com/x/iframe/index.m3u8",
    ]);
    expect(info?.segmentDirs).toEqual([]);
  });

  test("媒体播放列表：分片目录（含 EXT-X-MAP 初始化段、跨域绝对 URL）去重", () => {
    const info = parseHlsPlaylist(MEDIA, "https://cdn.example.com/x/url_0/720p.m3u8");
    expect(info?.children).toEqual([]);
    expect(info?.segmentDirs).toEqual([
      "https://cdn.example.com/x/url_0/init/",
      "https://cdn.example.com/x/url_0/url_462/",
      "https://cdn.example.com/x/url_0/url_463/",
      "https://edge.example.com/abs/",
    ]);
  });

  test("正文只记录实际媒体引用，去重初始化段、分片、低延迟分片，排除密钥和预加载提示", () => {
    const url = "https://cdn.example/live/main.m3u8";
    const info = parseHlsPlaylist([
      "#EXTM3U", '#EXT-X-KEY:METHOD=AES-128,URI="key.bin"', '#EXT-X-MAP:URI="init.mp4"',
      "#EXTINF:6,", "../file.mp4?id=1", "#EXTINF:6,", "../file.mp4?id=1",
      '#EXT-X-PART:DURATION=0.2,URI="https://edge.example/chunk?i=3"',
      '#EXT-X-PRELOAD-HINT:TYPE=PART,URI="next.mp4"',
    ].join("\n"), url);
    expect(normalizeHlsPlaylist(JSON.parse(JSON.stringify(info)))?.segmentUrls).toEqual([
      "https://cdn.example/live/init.mp4", "https://cdn.example/file.mp4?id=1", "https://edge.example/chunk?i=3",
    ]);
  });

  test("长清单与跨边界载荷同时限制地址条数和总长度", () => {
    const base = "https://cdn.example/";
    const lines = Array.from({ length: 5000 }, (_, i) => `${base}${i}.mp4`);
    const info = parseHlsPlaylist(["#EXTM3U", ...lines].join("\n"), base);
    expect(info?.segmentUrls).toHaveLength(4096);
    expect(normalizeHlsPlaylist({ children: [], segmentDirs: [base], segmentUrls: lines })?.segmentUrls)
      .toEqual(info?.segmentUrls);
    const longBase = base + "a".repeat(2048) + "/";
    const expanded = parseHlsPlaylist(["#EXTM3U", ...lines.map((u) => u.slice(base.length))].join("\n"), longBase);
    expect(segmentChars(expanded!)).toBeLessThanOrEqual(384 * 1024);
    expect(hlsSegmentKeys(expanded!, (url) => url, "").has(longBase + "4999.mp4")).toBe(true);
    expect(normalizeHlsPlaylist({
      children: [], segmentDirs: [base], segmentUrls: ["javascript:alert(1)", {}, base + "a".repeat(400_000), lines[0]],
    })?.segmentUrls).toEqual([lines[0]]);
  });

  test("压缩地址校验目录和文件边界，参数内的斜杠不改变归属，所有组共享配额", () => {
    const dir = "https://cdn.example/a/";
    const raw = {
      children: [], segmentDirs: [dir], segmentUrls: [dir + "init.mp4"],
      segmentGroups: [
        null, { dir: "javascript:bad/", files: ["clip.mp4"] },
        { dir, files: ["a.mp4?ref=/playlist/x", "../clip.mp4", "sub/clip.mp4", null, "x".repeat(400_000)] },
        { dir, files: Array.from({ length: 20_000 }, (_, i) => i + ".mp4") },
      ],
    };
    const playlist = normalizeHlsPlaylist(raw)!;
    expect(playlist.segmentGroups).toHaveLength(1);
    expect(playlist.segmentGroups![0].files.length).toBeLessThanOrEqual(16 * 1024);
    const keys = hlsSegmentKeys(playlist, (url) => url, "");
    expect(keys.has(dir + "a.mp4?ref=/playlist/x")).toBe(true);
    expect(keys.has(dir + "init.mp4")).toBe(true);
    expect(keys.has(dir + "sub/clip.mp4")).toBe(false);
    expect(keys.has(dir + "19999.mp4")).toBe(false);
    expect(segmentChars(playlist)).toBeLessThanOrEqual(384 * 1024);
    expect(normalizeHlsPlaylist(playlist)).toEqual(playlist);
  });

  test("不是 #EXTM3U 开头返回 null", () => {
    expect(parseHlsPlaylist("<html></html>", "https://cdn.example.com/a.m3u8")).toBeNull();
  });

  test("主播放列表的各档属性（带宽 / 分辨率 / 帧率 / 编码 / 音频组）", () => {
    const info = parseHlsPlaylist(MASTER, "https://cdn.example.com/x/master.m3u8");
    expect(info?.variants).toEqual([
      { url: "https://cdn.example.com/x/url_0/720p.m3u8", bandwidth: 2000000, width: 1280, height: 720, audioGroup: true },
      { url: "https://cdn2.example.com/x/url_8/1080p.m3u8", bandwidth: 5000000, width: 1920, height: 1080, audioGroup: true },
    ]);
  });

  test("SAMPLE-AES / 非 identity KEYFORMAT 视为 DRM；AES-128 不算", () => {
    const aes = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\"\n#EXTINF:6,\nseg.ts\n";
    const fairplay = "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n#EXTINF:6,\nseg.ts\n";
    const widevine = "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"\n#EXTINF:6,\nseg.ts\n";
    expect(parseHlsPlaylist(aes, "https://c.example.com/a.m3u8")?.protected).toBeUndefined();
    expect(parseHlsPlaylist(fairplay, "https://c.example.com/a.m3u8")?.protected).toBe(true);
    expect(parseHlsPlaylist(widevine, "https://c.example.com/a.m3u8")?.protected).toBe(true);
  });

  test("每个分片单独一个目录时收敛为公共目录前缀；前缀退化到站点根时不收敛", () => {
    const perSegment = ["#EXTM3U", ...Array.from({ length: 40 }, (_, i) => `#EXTINF:2,\nurl_${500 + i}/seg.ts`)].join("\n");
    expect(parseHlsPlaylist(perSegment, "https://cdn.example.com/x/url_8/media.m3u8")?.segmentDirs)
      .toEqual(["https://cdn.example.com/x/url_8/"]);
    const atRoot = ["#EXTM3U", ...Array.from({ length: 40 }, (_, i) => `#EXTINF:2,\n/d${i}/seg.ts`)].join("\n");
    expect(parseHlsPlaylist(atRoot, "https://cdn.example.com/media.m3u8")?.segmentDirs).toHaveLength(16);
  });
});

test("同一份清单复用去重索引，切换规则、页面或分片窗口后重算", () => {
  const urls = ["https://cdn.example/chunk.mp4?cb=1"];
  const key = (url: string, page: string) => page + url;
  const playlist = { segmentUrls: urls };
  const first = hlsSegmentKeys(playlist, key, "a");
  expect(hlsSegmentKeys(playlist, key, "a")).toBe(first);
  expect(hlsSegmentKeys(playlist, key, "b").has("b" + urls[0])).toBe(true);
  expect(hlsSegmentKeys(playlist, (url) => url, "b").has(urls[0])).toBe(true);
  expect(hlsSegmentKeys({ ...playlist }, key, "a")).not.toBe(first);
});

describe("normalizeHlsPlaylist", () => {
  test("丢弃非 http(s) 与非字符串项；全空返回 null", () => {
    expect(normalizeHlsPlaylist({ children: ["javascript:alert(1)", 3, "https://a.com/b.m3u8"], segmentDirs: "x" }))
      .toEqual({ children: ["https://a.com/b.m3u8"], segmentDirs: [] });
    expect(normalizeHlsPlaylist({ children: [], segmentDirs: [] })).toBeNull();
    expect(normalizeHlsPlaylist(null)).toBeNull();
  });
});
