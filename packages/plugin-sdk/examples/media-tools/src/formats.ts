// 与 `flux` 无关的纯函数：文件名、ffmpeg 参数与 yt-dlp 结果的取舍。
import type { Target } from "./shared";

const MEDIA = /\.(mp4|m4v|mkv|webm|mov|avi|flv|ts|wmv|mp3|m4a|aac|flac|wav|ogg|opus)$/i;

export const isMedia = (name: string): boolean => MEDIA.test(name);

/**
 * 输出文件名：与原文件同名，换扩展名；原本就是该格式时加后缀，不覆盖原文件。
 * `copy` 是之前没转完、留下半个文件的次数，不为 0 时加编号。
 */
export function outputName(source: string, target: Target, copy = 0): string {
  const stem = source.replace(/\.[^.]+$/, "") + (source.toLowerCase().endsWith(`.${target}`) ? ".converted" : "");
  return `${stem}${copy > 0 ? ` (${copy})` : ""}.${target}`;
}

/** 以 `-` 开头的文件名会被当成选项。 */
export const asPath = (name: string): string => (name.startsWith("-") ? `./${name}` : name);

export interface Codecs {
  video: string | null;
  audio: string | null;
}

export function codecsOf(ffprobeJson: string): Codecs {
  const { streams = [] } = JSON.parse(ffprobeJson) as { streams?: { codec_type?: string; codec_name?: string }[] };
  const of = (type: string) => streams.find((stream) => stream.codec_type === type)?.codec_name ?? null;
  return { video: of("video"), audio: of("audio") };
}

/** 已有同名文件时不覆盖。能直接放进 MP4 的编码只换容器，几秒完成。 */
export function convertArgs(source: string, output: string, target: Target, codecs: Codecs): string[] {
  const input = ["-n", "-i", asPath(source)];
  if (target === "mp3") return [...input, "-vn", "-c:a", "libmp3lame", "-q:a", "2", asPath(output)];
  const video = ["h264", "hevc", "av1"].includes(codecs.video ?? "") ? ["copy"] : ["libx264", "-preset", "veryfast", "-crf", "22", "-pix_fmt", "yuv420p"];
  const audio = ["aac", "mp3"].includes(codecs.audio ?? "") ? "copy" : "aac";
  return [...input, "-map", "0:v:0", "-map", "0:a:0?", "-c:v", ...video, "-c:a", audio, "-movflags", "+faststart", asPath(output)];
}

/** 工具输出的最后一行非空文字，通常就是失败原因。 */
export const lastLine = (text: string): string => text.trim().split("\n").at(-1)?.trim().slice(0, 300) ?? "";

/** 转换失败的原因，成功时为 `null`。FFmpeg 因 `-n` 跳过已有文件时，新版的退出码也是 0，只能看输出。 */
export function convertError(result: { code: number; timedOut: boolean; stderr: string }): string | null {
  const skipped = result.stderr.split("\n").find((line) => /^File '.*' already exists\./.test(line));
  if (skipped) return skipped.replace(/ Exiting\.\s*$/, "");
  if (result.code === 0) return null;
  // 被系统结束时没有任何输出。
  return result.timedOut ? "timeout" : lastLine(result.stderr) || `exit code ${result.code}`;
}

/** `yt-dlp -J` 里用得到的字段。编码为 `"none"` 表示没有这一轨，`null` 或缺失表示不知道。 */
export interface RawFormat {
  format_id: string;
  url?: string | null;
  ext?: string | null;
  protocol?: string | null;
  vcodec?: string | null;
  acodec?: string | null;
  height?: number | null;
  abr?: number | null;
  filesize?: number | null;
  filesize_approx?: number | null;
  http_headers?: Record<string, string> | null;
}

const isAudio = (format: RawFormat): boolean => format.vcodec === "none" && format.acodec !== "none";

/**
 * 能单独下载的格式：带声音的视频按清晰度从高到低，最后是码率最高的纯音频。
 * 只有画面的格式要与音频合并，这里不列。
 */
export function pickFormats(formats: readonly RawFormat[]): RawFormat[] {
  const usable = formats.filter((format) => format.url && /^(https?|m3u8)/.test(format.protocol ?? "https"));
  // 不知道编码的（直链常见）按有画面有声音处理。
  const complete = usable.filter((format) => format.vcodec !== "none" && format.acodec !== "none");
  const byHeight = new Map<number, RawFormat>();
  for (const format of complete) byHeight.set(format.height ?? 0, format);
  const audio = usable.filter(isAudio).sort((a, b) => (b.abr ?? 0) - (a.abr ?? 0));
  return [...[...byHeight.values()].sort((a, b) => (b.height ?? 0) - (a.height ?? 0)), ...audio.slice(0, 1)];
}

export function formatLabel(format: RawFormat): string {
  const size = format.filesize ?? format.filesize_approx;
  const quality = format.height ? `${format.height}p` : isAudio(format) && format.abr ? `${Math.round(format.abr)} kbps` : null;
  return [quality, format.ext, size ? `${(size / 1_000_000).toFixed(1)} MB` : null].filter(Boolean).join(" · ");
}

/** 标题去掉不能用在文件名里的字符，留出扩展名的长度。 */
export function fileNameOf(title: string, ext: string): string {
  const stem = [...title.replace(/[\\/:*?"<>|\u0000-\u001f]/g, " ").replace(/\s+/g, " ").trim()].slice(0, 80).join("").replace(/[. ]+$/, "");
  return `${stem || "media"}.${ext}`;
}
