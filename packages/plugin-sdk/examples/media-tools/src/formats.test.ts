import { describe, expect, test } from "bun:test";
import { asPath, codecsOf, convertArgs, convertError, fileNameOf, formatLabel, outputName, pickFormats } from "./formats";

describe("转换", () => {
  test("跳过已有文件不算成功，尽管退出码是 0", () => {
    const stderr = "File './a.mp3' already exists. Exiting.\nError opening output file ./a.mp3.\n";
    expect(convertError({ code: 0, timedOut: false, stderr })).toBe("File './a.mp3' already exists.");
    expect(convertError({ code: 0, timedOut: false, stderr: "deprecated pixel format\n" })).toBeNull();
    expect(convertError({ code: -1, timedOut: true, stderr: "" })).toBe("timeout");
    expect(convertError({ code: 1, timedOut: false, stderr: "x\nNo space left on device\n" })).toBe("No space left on device");
    expect(convertError({ code: 137, timedOut: false, stderr: "" })).toBe("exit code 137");
  });

  test("输出不覆盖原文件", () => {
    expect(outputName("a.b.mkv", "mp4")).toBe("a.b.mp4");
    expect(outputName("Clip.MP4", "mp4")).toBe("Clip.converted.mp4");
    expect(outputName("noext", "mp3")).toBe("noext.mp3");
    expect(outputName("a.mkv", "mp4", 2)).toBe("a (2).mp4");
  });

  test("以 - 开头的文件名不会被当成选项", () => {
    expect(asPath("-y.mp4")).toBe("./-y.mp4");
    expect(convertArgs("-y.mkv", "-y.mp3", "mp3", { video: null, audio: "aac" })).toContain("./-y.mp3");
  });

  test("能放进 MP4 的编码只换容器，其余重新编码", () => {
    const codecs = codecsOf('{"streams":[{"codec_type":"video","codec_name":"h264"},{"codec_type":"audio","codec_name":"opus"}]}');
    expect(codecs).toEqual({ video: "h264", audio: "opus" });
    const args = convertArgs("a.mkv", "a.mp4", "mp4", codecs);
    expect(args[args.indexOf("-c:v") + 1]).toBe("copy");
    expect(args[args.indexOf("-c:a") + 1]).toBe("aac");
    expect(convertArgs("a.webm", "a.mp4", "mp4", { video: "vp9", audio: null })).toContain("libx264");
  });
});

describe("解析结果", () => {
  test("同一清晰度留最后一个，纯音频只留码率最高的，只有画面的不列", () => {
    const url = "https://example.com/f";
    const formats = pickFormats([
      { format_id: "a1", url, vcodec: "none", acodec: "opus", abr: 64 },
      { format_id: "a2", url, vcodec: "none", acodec: "aac", abr: 128 },
      { format_id: "v", url, vcodec: "h264", acodec: "none", height: 1080 },
      { format_id: "720a", url, vcodec: "h264", acodec: "aac", height: 720 },
      { format_id: "720b", url, vcodec: "h264", acodec: "aac", height: 720 },
      { format_id: "360", url, vcodec: "h264", acodec: "aac", height: 360 },
      { format_id: "rtmp", url, protocol: "rtmp", vcodec: "h264", acodec: "aac", height: 2160 },
    ]);
    expect(formats.map((format) => format.format_id)).toEqual(["720b", "360", "a2"]);
  });

  test("直链页面没有编码信息也能下载", () => {
    // yt-dlp 对直链与 archive.org 给出的就是 `null`。
    const unknown = { protocol: "https", vcodec: null, acodec: null, abr: null, filesize_approx: null };
    const formats = pickFormats([
      { ...unknown, format_id: "mp4", url: "https://example.com/a.mp4", ext: "mp4", height: null, filesize: null },
      { ...unknown, format_id: "1", url: "https://example.com/b.mp4", ext: "mp4", height: 360, filesize: 61_878_609 },
    ]);
    expect(formats.map(formatLabel)).toEqual(["360p · mp4 · 61.9 MB", "mp4"]);
  });

  test("标题里的路径字符与空标题", () => {
    expect(fileNameOf('a/b: "c"?', "mp4")).toBe("a b c.mp4");
    expect(fileNameOf("..", "mp4")).toBe("media.mp4");
    expect(fileNameOf("😀".repeat(100), "mp4")).toBe(`${"😀".repeat(80)}.mp4`);
  });
});
