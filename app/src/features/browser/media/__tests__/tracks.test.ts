// 音视频分开的资源：同一组的画质合成一项，单独观察到的轨不另列，只知道画面大小时不当作整个文件的大小。
import { describe, expect, test } from "nsh/test";
import type { PageResource } from "../../component";
import type { MediaItem } from "../grouping";
import { detailOf, linkOf, namesOf } from "../labels";
import { chosenSource, mediaOf } from "../resources";
import { MB, receiveResources, resource } from "./samples";

let tabs = 0;
function load(...added: Partial<PageResource>[]): { tab: string; items: readonly MediaItem[] } {
  tabs += 1;
  const tab = `tracks-${tabs}`;
  receiveResources(tab, { reset: true, added: added.map(resource) });
  return { tab, items: mediaOf(tab).items };
}

const urlsOf = (item: MediaItem): string[] => item.sources.map((source) => source.resource.url);

const SOUND = "https://cdn.example.com/dash/audio-128k.m4s";
const track = (height: number, patch: Partial<PageResource> = {}): Partial<PageResource> => ({
  url: `https://cdn.example.com/dash/video-${height}.m4s`,
  height,
  width: (height * 16) / 9,
  size: height * 100_000,
  durationMs: 600_000,
  audioUrl: SOUND,
  group: "BV1",
  ...patch,
});

describe("音视频分轨", () => {
  test("同一组的几种画质是一项，画质高的在前", () => {
    const { items } = load(track(480), track(1080), track(720));
    expect(items.length).toBe(1);
    expect(items[0]!.sources.map(({ lines }) => lines)).toEqual([1080, 720, 480]);
    expect(items[0]!.main).toBe(true);
  });

  test("地址只差认不出的参数时靠画面大小分开", () => {
    const url = (id: number) => `https://cdn.example.com/playurl?id=${id}`;
    const { items } = load(track(1080, { url: url(1) }), track(720, { url: url(1) }));
    expect(items[0]!.sources.map(({ lines }) => lines)).toEqual([1080, 720]);
  });

  test("同组里时长明显不同的分开", () => {
    const next = track(720, { url: "https://cdn.example.com/dash/next-720.m4s", durationMs: 95_000 });
    const { items } = load(track(1080), next);
    expect(items.map(urlsOf)).toEqual([[track(1080).url!], [next.url!]]);
  });

  test("同组里同一画质的两个文件是两个视频", () => {
    const other = track(720, {
      url: "https://cdn.example.com/dash/clip-two.m4s",
      audioUrl: "https://cdn.example.com/dash/clip-two-sound.m4s",
    });
    const { items } = load(track(720), other);
    expect(items.map(urlsOf)).toEqual([[track(720).url!], [other.url!]]);
  });

  test("配同一条音轨的同一画质是两档帧率，仍是一项", () => {
    const smooth = track(1080, { url: "https://cdn.example.com/dash/video-1080-fps60.m4s", size: null });
    expect(load(track(1080), smooth).items.length).toBe(1);
  });

  test("只是签名换了的同一个文件不分开", () => {
    const signed = (sign: string) => track(720, { url: `https://cdn.example.com/dash/video-720.m4s?sign=${sign}` });
    const { items } = load(signed("a"), signed("b"));
    expect(items.map((item) => item.sources.length)).toEqual([1]);
  });

  test("规则给了名字就用它，没给才用网页标题", () => {
    const { tab, items } = load(track(720, { name: "第一集" }), track(720, { group: "BV2", url: "https://cdn.example.com/dash2/v.m4s" }));
    const names = namesOf(mediaOf(tab), "网页标题");
    expect(items.map(({ key }) => names.get(key)?.fileName)).toEqual(["第一集.mp4", "网页标题.mp4"]);
  });

  test("不同的组不合并", () => {
    const { items } = load(track(720), track(720, { group: "BV2", url: "https://cdn.example.com/dash2/video-720.m4s" }));
    expect(items.length).toBe(2);
  });

  test("网络请求里单独看到的画面轨和声音轨不另列：拿它们下载没有声音或没有画面", () => {
    const paired = track(1080);
    const { items } = load(
      { url: paired.url!, size: 108 * MB },
      { url: SOUND, kind: "audio", size: 9 * MB, durationMs: 600_000 },
      paired,
    );
    expect(items.map(urlsOf)).toEqual([[paired.url!]]);
  });

  const MAIN = "https://cdn.example.com/films/feature.mp4";
  /** 广告框架把主框架正在播放的地址报成自己的音轨。 */
  const claim: Partial<PageResource> = {
    id: "ad",
    url: "https://ads.example.net/clip.m4s",
    height: 1080,
    width: 1920,
    audioUrl: MAIN,
    group: "ad",
  };

  test("别的条目把主框架的视频报成音轨：视频照样列出", () => {
    const { items } = load({ id: "film", url: MAIN, size: 900 * MB, standalone: true }, claim);
    expect(items.map(urlsOf)).toContainEqual([MAIN]);
  });

  test("只有子框架见过的整文件照常配对，不另列它的轨", () => {
    const paired = track(1080);
    const { items } = load({ url: SOUND, kind: "audio", size: 9 * MB }, { url: paired.url!, size: 108 * MB }, paired);
    expect(items.map(urlsOf)).toEqual([[paired.url!]]);
  });

  test("主框架后来补报这是音轨：单独那一项收起", () => {
    const { tab, items } = load({ id: "sound", url: SOUND, kind: "audio", size: 9 * MB, standalone: true }, track(1080));
    expect(items.map(urlsOf)).toContainEqual([SOUND]);
    receiveResources(tab, { reset: false, added: [resource({ id: "sound", url: SOUND, kind: "audio", size: 9 * MB })] });
    expect(mediaOf(tab).items.map(urlsOf)).toEqual([[track(1080).url!]]);
  });

  test("组里只有声音的那一项收进「其他」", () => {
    const { items } = load(track(1080), { url: SOUND, kind: "audio", group: "BV1", durationMs: 600_000, size: 9 * MB });
    expect(items.map((item) => [item.kind, item.main])).toEqual([
      ["video", true],
      ["audio", false],
    ]);
  });

  test("只知道画面那一份的大小：不写大小，也不交给新建下载", () => {
    const { tab, items } = load(track(1080));
    const page = mediaOf(tab);
    const source = chosenSource(page, items[0]!);
    expect(detailOf(items[0]!, source)).not.toContain("MB");
    expect(linkOf(source.resource, undefined).size).toBe(null);
  });
});
