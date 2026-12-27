import { describe, expect, test } from "nsh/test";
import { prefs } from "../../../../store";
import { destinationOf } from "../../address";
import { MAX_VISITS, withTitle, withVisit } from "../history";
import {
  bookmarks,
  BOOKMARKS_KEY,
  clearBookmarks,
  isBookmarked,
  MAX_TITLE,
  parsePages,
  putBookmark,
  renameBookmark,
  type SavedPage,
  toggleBookmark,
} from "../library";
import { idleSuggestions, pastedDestination, type Suggestion, typedSuggestions } from "../suggestions";
import { pages } from "./harness";

const urls = (list: readonly SavedPage[]): string[] => list.map((page) => page.url);
const listed = (rows: readonly Suggestion[]): string[] => rows.flatMap((row) => (row.kind === "page" ? [row.page.url] : []));

function search(query: string, saved: readonly SavedPage[], visited: readonly SavedPage[]): string[] {
  const to = destinationOf(query, "bing");
  return to === null ? [] : listed(typedSuggestions(to, query, saved, visited));
}

const page = (url: string, title = ""): SavedPage => ({ url, title, at: 0 });

describe("历史", () => {
  /** 按先后访问过这些网页之后的历史。 */
  const visited = (...pages: readonly (readonly [url: string, title: string])[]): readonly SavedPage[] =>
    pages.reduce<readonly SavedPage[]>((all, [url, title], index) => withVisit(all, url, title, index), []);

  test("同一网址只留最近一次，最新在前，最多 500 条", () => {
    const many = Array.from({ length: MAX_VISITS + 20 }, (_, index) => [`https://example.com/${index}`, `第 ${index} 页`] as const);
    const all = visited(...many, ["https://example.com/300", "又看了一次"]);
    expect(all.length).toBe(MAX_VISITS);
    expect(all[0]).toMatchObject({ url: "https://example.com/300", title: "又看了一次" });
    expect(new Set(urls(all)).size).toBe(MAX_VISITS);
    // 最早的先被挤掉。
    expect(urls(all)).not.toContain("https://example.com/19");
    expect(urls(all)).toContain("https://example.com/20");
  });

  test("载入完成时还没有标题，先沿用上次的", () => {
    expect(visited(["https://example.com/", "首页"], ["https://example.com/", ""]).map(({ title }) => title)).toEqual(["首页"]);
  });

  test("只换标题不改次序与时刻", () => {
    const all = visited(["https://a.example.com/", "收件箱"], ["https://b.example.com/", "文档"]);
    expect(withTitle(all, "https://me:s3cret@a.example.com/", "(1) 收件箱")).toEqual([all[0]!, { ...all[1]!, title: "(1) 收件箱" }]);
    // 没有变化时是同一个数组，不会再写一次文件。
    expect(withTitle(all, "https://a.example.com/", "收件箱")).toBe(all);
    expect(withTitle(all, "https://other.example.com/", "没访问过")).toBe(all);
  });

  test("过长的标题截断，不留下半个表情", () => {
    expect(visited(["https://example.com/", `${"长".repeat(MAX_TITLE - 1)}😀尾巴`])[0]?.title).toBe("长".repeat(MAX_TITLE - 1));
  });

  test("不是网页的地址不记", () => {
    const others = ["about:blank", "data:text/html,hi", "javascript:void(0)", "blob:https://example.com/1", ""];
    expect(visited(...others.map((url) => [url, ""] as const))).toEqual([]);
  });
});

describe("读到损坏的内容", () => {
  const good = JSON.stringify(page("https://good.example.com/", "好的"));
  const old = JSON.stringify(page("https://user:pass@old.example.com/", "旧的"));

  test("只丢坏的条目，其余保留，账号密码去掉", () => {
    const broken = [
      "{",
      "null",
      "[]",
      "42",
      `{"url":"https://no-title.example.com/","at":0}`,
      `{"url":5,"title":"","at":0}`,
      `{"url":"javascript:alert(1)","title":"","at":0}`,
      good.slice(0, 20),
    ];
    expect(urls(parsePages([...broken, good, "", old, good].join("\n")))).toEqual([
      "https://good.example.com/",
      "https://old.example.com/",
    ]);
    expect(parsePages("整段都不是网页列表")).toEqual([]);
  });

  test("坏内容之上仍能继续记", async () => {
    await prefs.set(BOOKMARKS_KEY, `${good}\n{"url":`);
    toggleBookmark("https://new.example.com/", "新的");
    expect(urls(bookmarks())).toEqual(["https://new.example.com/", "https://good.example.com/"]);
  });
});

describe("书签", () => {
  test("带不带账号密码是同一个；存下来的不带", () => {
    clearBookmarks();
    toggleBookmark("https://user:p%40ss@example.com/a", "  文件  ");
    expect(isBookmarked("https://example.com/a")).toBe(true);
    expect(isBookmarked("https://other:x@example.com/a")).toBe(true);
    expect(prefs.get(BOOKMARKS_KEY, "")).not.toContain("p%40ss");
    expect(bookmarks()[0]?.title).toBe("文件");
    toggleBookmark("https://example.com/a", "文件");
    expect(bookmarks()).toEqual([]);
  });

  test("改名不动次序；放回删掉的回到原处", () => {
    clearBookmarks();
    for (const name of ["c", "b", "a"]) toggleBookmark(`https://${name}.example.com/`, name);
    const [, second] = bookmarks();
    toggleBookmark("https://b.example.com/", "");
    renameBookmark("https://c.example.com/", "改过");
    putBookmark(second!, 1);
    expect(bookmarks().map(({ title }) => title)).toEqual(["a", "b", "改过"]);
  });
});

describe("输入页的次序", () => {
  const saved = [page("https://docs.example.org/ubuntu", "手册")];
  const visited = [
    page("https://news.example.com/2026/ubuntu-release", "新闻"),
    page("https://blog.example.com/", "Ubuntu 使用笔记"),
    page("https://releases.ubuntu.com/26.04/", "Releases"),
    page("https://www.ubuntu.com/", "Enterprise Open Source"),
    page("https://docs.example.org/ubuntu", "手册"),
    page("https://other.example.com/", "别的"),
  ];

  test("开头对得上的在前，然后是站点名，再是路径与标题；书签与历史重复时只列书签", () => {
    expect(search("ubuntu", saved, visited)).toEqual([
      "https://www.ubuntu.com/",
      "https://releases.ubuntu.com/26.04/",
      "https://docs.example.org/ubuntu",
      "https://news.example.com/2026/ubuntu-release",
      "https://blog.example.com/",
    ]);
    const to = destinationOf("ubuntu", "bing")!;
    expect(typedSuggestions(to, "ubuntu", saved, visited)[0]).toEqual({ kind: "go", key: "go", to });
  });

  test("大小写、协议与 www. 不影响；几个词可以分开对上", () => {
    for (const query of ["https://www.UBUNTU.com/", "www.ubuntu.com", "Ubuntu.com"]) {
      expect(search(query, [], visited)[0]).toBe("https://www.ubuntu.com/");
    }
    expect(search("笔记 ubuntu", [], visited)).toEqual(["https://blog.example.com/"]);
    expect(search("没有这样的网页", saved, visited)).toEqual([]);
  });

  test("还没输入时不列正在看的网页", () => {
    const rows = idleSuggestions(null, visited[0]!.url, [], visited);
    expect(rows[0]?.kind).toBe("paste");
    expect(listed(rows)).toEqual(urls(visited.slice(1)));
  });
});

describe("粘贴并打开", () => {
  test("网址、下载链接与分享文字里的网址", () => {
    expect(pastedDestination("example.com/a", "bing")).toEqual({ kind: "page", url: "https://example.com/a" });
    expect(pastedDestination("magnet:?xt=urn:btih:1", "bing")?.kind).toBe("download");
    expect(pastedDestination("【视频】看看这个：https://v.example.com/x?a=1。复制打开", "bing")).toEqual({
      kind: "page",
      url: "https://v.example.com/x?a=1",
    });
  });

  test("普通文字不直接搜索：可能是密码", () => {
    expect(pastedDestination("hunter2 correct horse", "bing")).toBeNull();
  });
});

test("500 条历史与 100 个书签时，每次输入的匹配都在一帧内", () => {
  const visited = pages(500, (index) => ({ url: `https://site-${index}.example.com/${"path/".repeat(20)}${index}`, title: `网页标题 ${"字".repeat(80)} ${index}` }));
  const saved = pages(100, (index) => ({ url: `https://saved-${index}.example.com/` }));
  const query = "example.com/path 499";
  let slowest = 0;
  // 第一次输入要给全部条目算好可搜文字，也算在内。
  for (let length = 1; length <= query.length; length += 1) {
    const start = performance.now();
    const found = search(query.slice(0, length), saved, visited);
    slowest = Math.max(slowest, performance.now() - start);
    // 行数多了，慢的是列表更新。
    expect(found.length <= 50).toBe(true);
  }
  console.log(`最慢一次匹配：${slowest.toFixed(1)} ms`);
  expect(slowest).toBeLessThan(16);
});
