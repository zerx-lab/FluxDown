/**
 * 「开发者的房间」的音乐,来自网易云音乐。
 *
 * - GET /api/room-music        → 曲池:官方热歌榜里不需要会员的歌,含歌名、歌手、封面与时长
 * - GET /api/room-music?id=<n> → 302 到音频地址;只认开场曲与曲池里的歌,音频由浏览器直接向网易云取
 */
import type { APIRoute } from "astro";
import { createSwr } from "@/lib/api-cache";
import { OPENERS, type RoomMusicPayload, type Track } from "@/lib/room-music";

export const prerender = false;

const ORIGIN = "https://music.163.com";
/** 网易云官方「热歌榜」 */
const CHART = 3778678;
const HEADERS = { Referer: `${ORIGIN}/`, "User-Agent": "Mozilla/5.0" };
const TIMEOUT_MS = 8000;
const HOUR = 60 * 60_000;
/** 0 = 免费,8 = 免费听标准音质;其余要会员或购买 */
const FREE: ReadonlySet<number> = new Set([0, 8]);

interface ChartTrack {
  id: number;
  fee: number;
  name: string;
  ar: { name: string }[];
  al: { picUrl?: string | null };
  /** 时长(毫秒) */
  dt: number;
}

interface ChartResponse {
  code: number;
  playlist?: { tracks: ChartTrack[] };
}

const isOpener = (id: number) => OPENERS.some((track) => track.id === id);
const isMedia = (url: URL) => url.hostname.endsWith(".music.126.net");

/** 网易云给的是 http 地址,在 https 页面里会被当作混合内容;不是它自家的图就不用 */
function coverUrl(raw: string | null | undefined): string {
  if (!raw || !URL.canParse(raw)) return "";
  const url = new URL(raw);
  url.protocol = "https:";
  return isMedia(url) ? url.href : "";
}

const toTrack = ({ id, name, ar, al, dt }: ChartTrack): Track => ({ id, name, artist: ar.map((artist) => artist.name).join(" / "), cover: coverUrl(al.picUrl), seconds: Math.floor(dt / 1000) });

const readPool = createSwr(
  async (): Promise<Track[]> => {
    const res = await fetch(`${ORIGIN}/api/v6/playlist/detail?id=${CHART}&n=200`, { headers: HEADERS, signal: AbortSignal.timeout(TIMEOUT_MS) });
    if (!res.ok) throw new Error(`NetEase chart: HTTP ${res.status}`);
    const body: ChartResponse = await res.json();
    const tracks = (body.playlist?.tracks ?? []).filter((track) => FREE.has(track.fee) && !isOpener(track.id)).map(toTrack);
    if (tracks.length === 0) throw new Error(`NetEase chart: no playable tracks (code ${body.code})`);
    return tracks;
  },
  { freshMs: 6 * HOUR, staleMs: 48 * HOUR },
);

/** 音频的临时地址;没有版权或已下架时为 null。 */
async function audioUrl(id: number): Promise<string | null> {
  const res = await fetch(`${ORIGIN}/song/media/outer/url?id=${id}.mp3`, { headers: HEADERS, redirect: "manual", signal: AbortSignal.timeout(TIMEOUT_MS) });
  const location = res.headers.get("location");
  if (!location) throw new Error(`NetEase audio ${id}: HTTP ${res.status} without a redirect`);
  const url = new URL(location, ORIGIN);
  if (!isMedia(url)) return null;
  url.protocol = "https:";
  return url.href;
}

const json = (body: unknown, status: number, cache: string) =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json; charset=utf-8", "Cache-Control": cache } });

export const GET: APIRoute = async ({ url }) => {
  const param = url.searchParams.get("id");
  try {
    if (param === null) {
      const payload: RoomMusicPayload = { tracks: (await readPool()).data };
      return json(payload, 200, "public, max-age=3600");
    }
    const id = Number(param);
    const known = isOpener(id) || (Number.isSafeInteger(id) && id > 0 && (await readPool()).data.some((track) => track.id === id));
    const audio = known ? await audioUrl(id) : null;
    if (!audio) return json({ error: "Track is not available" }, 404, "no-store");
    // 地址带时效签名,不能缓存
    return new Response(null, { status: 302, headers: { Location: audio, "Cache-Control": "no-store" } });
  } catch (error) {
    console.error("[room-music] failed", error);
    return json({ error: "Music is unavailable" }, 502, "no-store");
  }
};
