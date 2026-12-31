import { describe, expect, test } from "bun:test";
import { matchesPage } from "./match-pattern";

const hit = (pattern: string, url: string) => matchesPage(url, [pattern], []);

describe("match pattern", () => {
  test("通配子域含裸域，不含形似的域", () => {
    expect(hit("https://*.bilibili.com/*", "https://bilibili.com/")).toBe(true);
    expect(hit("https://*.bilibili.com/*", "https://www.Bilibili.com./video/1")).toBe(true);
    expect(hit("https://*.bilibili.com/*", "https://evilbilibili.com/")).toBe(false);
    expect(hit("https://*.bilibili.com/*", "https://bilibili.com.evil.test/")).toBe(false);
    expect(hit("https://bilibili.com/*", "https://www.bilibili.com/")).toBe(false);
  });

  test("协议", () => {
    expect(hit("*://a.test/*", "http://a.test/")).toBe(true);
    expect(hit("*://a.test/*", "ftp://a.test/")).toBe(false);
    expect(hit("https://a.test/*", "http://a.test/")).toBe(false);
    expect(hit("https://a.test/*", "about:blank")).toBe(false);
  });

  test("端口：没写匹配任意，写了要相同", () => {
    expect(hit("http://localhost/*", "http://localhost:8080/")).toBe(true);
    expect(hit("http://localhost:*/*", "http://localhost:8080/")).toBe(true);
    expect(hit("http://localhost:8080/*", "http://localhost:8081/")).toBe(false);
    expect(hit("https://a.test:443/*", "https://a.test/")).toBe(true);
  });

  test("路径含查询串，不含片段", () => {
    expect(hit("https://a.test/video/*", "https://a.test/video/")).toBe(true);
    expect(hit("https://a.test/video/*", "https://a.test/videos/1")).toBe(false);
    expect(hit("https://a.test/watch?v=*", "https://a.test/watch?v=9#t=1")).toBe(true);
    expect(hit("https://a.test/*/play*end", "https://a.test/x/play-the-end")).toBe(true);
    expect(hit("https://a.test/a*a", "https://a.test/a")).toBe(false);
  });

  test("<all_urls>、excludeMatches 与写错的模式", () => {
    expect(hit("<all_urls>", "http://x.test:1/y?z")).toBe(true);
    expect(hit("<all_urls>", "data:text/html,1")).toBe(false);
    expect(matchesPage("https://a.test/x/1", ["<all_urls>"], ["https://a.test/x/*"])).toBe(false);
    expect(matchesPage("https://a.test/y", ["<all_urls>"], ["https://a.test/x/*"])).toBe(true);
    for (const bad of ["a.test", "https://a.test", "https://*a.test/*", "https:///*", ""]) {
      expect(hit(bad, "https://a.test/")).toBe(false);
    }
  });
});
