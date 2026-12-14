import { describe, expect, test } from "bun:test";
import { compileBundled } from "@/rules/engine";
import { parseHlsResponse } from "@/utils/hls-playlist";
import { bodySniffMode, isMediaResponse, MAX_SNIFF_CL, MAX_SNIFF_READ, readBounded, readSniffBody, SNIFF_PREFIX } from "./sniff-body";

const classify = compileBundled().classify;
const base = "https://cdn.example";
const binary = "application/octet-stream";
const playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\nseg.ts\n#EXT-X-ENDLIST\n";
const mode = (path: string, ct = binary) => bodySniffMode(base + path, ct, classify);

describe("响应正文读取决策", () => {
  test("通用类型的签名清单进入正文校验，查询参数里的文件名不改变读取策略", async () => {
    for (const path of [
      "/encfile?sign=1", "/playlist?sign=2", "/manifest?sign=3", "/manifest",
      "/api/PLAYLIST/?sign=a%2Fb&source=part.ts", "/encfile?redirect=/playlist",
    ]) {
      const plan = mode(path);
      expect(plan).not.toBe("skip");
      if (plan === "skip") continue;
      const response = new Response(playlist);
      const text = await readSniffBody(response.clone(), plan, binary);
      expect(parseHlsResponse(text!, base + path, binary)?.segmentUrls)
        .toEqual([new URL("seg.ts", base + path).href]);
      expect(await response.text()).toBe(playlist);
    }
  });

  test("通用 playlist 只查清单，不凭路径或 M3U 文件头升级为 HLS", async () => {
    for (const ct of ["", "text/plain; charset=utf-8", binary]) {
      expect(mode("/playlist?sign=1", ct)).toBe("manifest");
    }
    const radio = "#EXTM3U\n#EXTINF:6,Radio\nhttps://station.example/live.mp3\n";
    const text = await readSniffBody(new Response(radio), "manifest", binary);
    expect(parseHlsResponse(text!, base + "/playlist?sign=1", binary)).toBeNull();
    expect(mode("/playlist?user=1", "application/json")).toBe("skip");
    expect(mode("/playlist/list", "application/json")).toBe("skip");
    expect(mode("/manifest.webmanifest", "application/manifest+json")).toBe("skip");
  });

  test("清单目录、签名参数和分片专用类型不会让明确的媒体分片进入正文读取", () => {
    for (const dir of ["manifest", "playlist"]) {
      for (const ext of ["ts", "m4s", "mp4", "m4a", "webm", "aac"]) {
        expect(mode("/" + dir + "/001." + ext + "?next=/manifest/main.mpd")).toBe("skip");
      }
      for (const ct of ["video/mp2t", "audio/iso.segment", "video/mp4", "image/jpeg"]) {
        expect(mode("/" + dir + "?segment=3", ct)).toBe("skip");
      }
    }
    expect(mode("/playlist/chunk/27")).toBe("skip");
    expect(bodySniffMode("blob:https://cdn.example/playlist", binary, classify)).toBe("skip");
  });

  test("fetch 与 XHR 共用声明大小门槛，保留 MSE 来源归因的文件名线索", () => {
    const url = base + "/playlist?name=movie.mp4";
    expect(isMediaResponse(url, binary)).toBe(true);
    expect(bodySniffMode(url, binary, classify, MAX_SNIFF_CL)).toBe("manifest");
    expect(bodySniffMode(url, binary, classify, MAX_SNIFF_CL + 1)).toBe("skip");
    expect(bodySniffMode(base + "/manifest?sign=3", binary, classify, MAX_SNIFF_CL + 1)).toBe("skip");
  });

  test("明确清单和原有 DASH / JSON 接口仍读正文，遵守生效的 MIME 分类规则", () => {
    expect(mode("/playlist/track.m3u8?token=abc")).toBe("scan");
    expect(mode("/playlist/track.mpd?token=abc")).toBe("scan");
    expect(mode("/playlist", "AUDIO/X-MPEGURL; charset=utf-8")).toBe("scan");
    expect(mode("/playlist", "application/dash+xml")).toBe("scan");
    expect(mode("/manifest/video", "application/json")).toBe("scan");
    expect(mode("/api/list", "application/json")).toBe("scan");
    expect(bodySniffMode(base + "/playlist", binary, () => "video")).toBe("skip");
  });
});

const encode = (value: string) => new TextEncoder().encode(value);

function chunks(...values: Uint8Array[]) {
  let reads = 0;
  let cancelled = false;
  const stream = new ReadableStream<Uint8Array>({
    pull(controller) {
      const value = values[reads++];
      if (value) controller.enqueue(value);
      else controller.close();
    },
    cancel() { cancelled = true; },
  }, { highWaterMark: 0 });
  return { response: new Response(stream), reads: () => reads, cancelled: () => cancelled };
}

describe("流式正文预算", () => {
  test("分片与清单共用接口时，前缀跨块也能提前取消二进制旁路", async () => {
    for (const plan of ["manifest", "scan"] as const) {
      const body = chunks(new Uint8Array(7), new Uint8Array(SNIFF_PREFIX - 7), encode(playlist));
      expect(await readSniffBody(body.response, plan, binary)).toBeUndefined();
      expect(body.reads()).toBe(2);
      expect(body.cancelled()).toBe(true);
    }
  });

  test("前缀截在 UTF-8 字符和数据块之间不损坏清单，超出前缀的引用仍可解析", async () => {
    const text = "#EXTM3U\n#" + "x".repeat(SNIFF_PREFIX - 10) + "清单\n" + playlist.slice(8);
    const bytes = encode(text);
    const body = chunks(bytes.subarray(0, 4), bytes.subarray(4, SNIFF_PREFIX + 3), bytes.subarray(SNIFF_PREFIX + 3));
    expect(await readSniffBody(body.response, "manifest", binary)).toBe(text);
  });

  test("DASH XML 及通用类型的 JSON 可以继续读取，playlist 探测不深扫 JSON", async () => {
    const xml = '<?xml version="1.0"?><MPD>' + " ".repeat(600) + "</MPD>";
    const json = JSON.stringify({ description: "x".repeat(600), url: "/video.mp4" });
    expect(await readSniffBody(new Response(xml), "manifest", binary)).toBe(xml);
    expect(await readSniffBody(new Response(json), "scan", binary)).toBe(json);
    expect(await readSniffBody(new Response(json), "manifest", binary)).toBeUndefined();
  });

  test("单个大块也受字节上限约束，watcher 能区分读完和截断", async () => {
    const text = playlist + "x".repeat(MAX_SNIFF_READ);
    expect((await readSniffBody(new Response(text), "manifest", binary))?.length).toBe(MAX_SNIFF_READ);
    expect(await readBounded(new Response("full"), 8, 3)).toEqual({ text: "full", complete: true });
    const data = chunks(encode("abc"), encode("def"));
    expect(await readBounded(data.response, 10, 1)).toEqual({ text: "abc", complete: false });
    expect(data.cancelled()).toBe(true);
  });
});
