/** 「开发者的房间」歌单:开场曲与之后的播放顺序。浏览器与 `/api/room-music` 共用。 */

export interface Track {
  /** 网易云歌曲 id */
  id: number;
  name: string;
  artist: string;
  /** 专辑封面的 https 地址;没有时为空串 */
  cover: string;
  seconds: number;
}

/** 开场依次播放的歌 */
export const OPENERS: readonly Track[] = [
  {
    id: 3467937525,
    name: "太阳当空照(童谣后朋克版)",
    artist: "伍十六 / 江砚歌",
    cover: "https://p1.music.126.net/hMx-TlwANgHrz5g8pm9w4A==/109951174382121670.jpg",
    seconds: 155,
  },
  {
    id: 2645850301,
    name: "月亮船 (《快乐星球》电视剧片尾曲)",
    artist: "王英姿",
    cover: "https://p1.music.126.net/oklUJLH0XSPlvgnk7j5C1w==/109951170145286031.jpg",
    seconds: 240,
  },
];

export interface RoomMusicPayload {
  /** 开场曲之外能放的歌,按热歌榜的名次 */
  tracks: Track[];
}

/** 网易云图床按需缩放:边长 `size` 像素的方形封面。 */
export const coverAt = (cover: string, size: number): string => `${cover}?param=${size}y${size}`;

/** 洗牌后的新数组;`last` 是刚播完的那首,不会排在第一个。 */
export function shuffle(ids: readonly number[], last: number | null, random: () => number = Math.random): number[] {
  const order = [...ids];
  for (let i = order.length - 1; i > 0; i--) {
    const j = Math.floor(random() * (i + 1));
    [order[i], order[j]] = [order[j], order[i]];
  }
  if (order.length > 1 && order[0] === last) order.push(...order.splice(0, 1));
  return order;
}

/** 按歌单顺序从 `current` 的下一首排起,绕一圈以它自己收尾。 */
export function inOrder(ids: readonly number[], current: number): number[] {
  const next = ids.indexOf(current) + 1;
  return [...ids.slice(next), ...ids.slice(0, next)];
}

/** 歌名或歌手里含有 `query` 的歌;不分大小写,多个词都要命中。 */
export function findTracks(tracks: readonly Track[], query: string): readonly Track[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return tracks;
  return tracks.filter(({ name, artist }) => {
    const text = `${name} ${artist}`.toLowerCase();
    return words.every((word) => text.includes(word));
  });
}
