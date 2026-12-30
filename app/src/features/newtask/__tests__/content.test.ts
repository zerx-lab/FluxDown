// 外部分享的文字：外壳给的链接与原文不一致时以原文为准，一致时用外壳的。
import { describe, expect, test } from "nsh/test";
import { type CaptureRequest, sampleCapture } from "../../../bridge";
import { captureContent } from "../capture";
import { linksIn } from "../linksIn";
import { clean } from "../recognize";
import { type Opened, openNewTask, settle, sheetGone } from "./harness";
import cases from "./text-links.json";

const A = "https://a.example/1.zip";
const B = "https://b.example/2.zip";
const MOVIE = "https://a.example/get?name=My Movie.mkv&token=abc";
const PROXY = "http://127.0.0.1:7890";
const THUNDER = `thunder://${btoa(`AA${B}ZZ`)}`;

const request = (text: string, urls: readonly string[], more: Partial<CaptureRequest> = {}): CaptureRequest =>
  sampleCapture({ id: "c1", source: "share", text, links: urls.map((url) => ({ url, fileName: null, size: null })), ...more });

/** 外壳取链接到空白为止，也不取迅雷链接。 */
const shellLinks = (text: string): string[] =>
  linksIn(clean(text))
    .links.filter((url) => !url.startsWith("thunder:"))
    .map((url) => url.split(/\s/)[0]!);

describe("外壳给的链接与原文", () => {
  for (const { name, text, ...item } of cases) {
    const urls = shellLinks(text);
    // 磁力与 ed2k 由 `features/p2p` 登记，这里没有加载它。
    if (urls.length === 0 || /magnet:|ed2k:/.test(text) || ("confirm" in item && item.confirm)) continue;
    test(`可以直接下载的用外壳的：${name}`, () => {
      const { seed, paste } = captureContent(request(text, urls));
      expect([paste, seed.literal]).toEqual([null, urls]);
    });
  }

  test("一致时留着外壳给的文件名与大小", () => {
    const { seed, paste } = captureContent(request(`标题 ${A}`, [], { links: [{ url: A, fileName: "a.zip", size: 5 }] }));
    expect([paste, seed.suggested, seed.sizes]).toEqual([null, [[A, "a.zip"]], [[A, 5]]]);
  });

  test("系统编码过的网址与原文是同一个", () => {
    expect(captureContent(request("https://a.example/下载/1.zip", ["https://a.example/%E4%B8%8B%E8%BD%BD/1.zip"])).paste).toBeNull();
  });

  test("外壳没有去掉的零宽字符不进链接", () => {
    expect(captureContent(request(`${A}\u200b`, [`${A}\u200b`])).seed.literal).toEqual([A]);
  });

  test("原文里没有的链接照样留着", () => {
    const { seed, paste } = captureContent(request(`curl '${A}'`, [A, B]));
    expect([paste, seed.literal]).toEqual([`curl '${A}'`, [B]]);
  });

  test("登录信息只归外壳给的网站，不归原文里排在前面的", () => {
    const { seed } = captureContent(request(`${THUNDER}\n${A}`, [A], { cookies: "sid=a" }));
    expect(seed.options).toEqual({});
    expect(seed.owned).toEqual([{ scope: "site", urls: [A], values: { cookies: "sid=a" } }]);
  });
});

describe("只有原文、又带登录信息", () => {
  const values = { cookies: "sid=a", headers: { Authorization: "Bearer a" } };

  test("有来源页：只给来源页所在的网站，别的网站写明没有带上", async () => {
    const opened = await share(`${B}\n${A}`, [], { ...values, referer: "https://a.example/list" });
    await opened.app.press("id:new-options");
    expect(opened.says("登录信息只发给 a.example")).toBe(true);
    expect(await sent(opened)).toEqual({ [A]: ["sid=a", ""], [B]: ["", ""] });
    const headers = Object.fromEntries(opened.requests().flatMap(({ common, items }) => items.map(({ url }) => [url, [common.referrer ?? "", common.headers ?? {}]])));
    expect(headers).toEqual({ [A]: ["https://a.example/list", { Authorization: "Bearer a" }], [B]: ["", {}] });
  });

  test("没有来源页：只给第一条链接的网站", async () => {
    expect(await sent(await share(`${B}\n${A}`, [], values))).toEqual({ [A]: ["", ""], [B]: ["sid=a", ""] });
  });

  test("来源页是别的网站：两边都不带，并写明", async () => {
    const opened = await share(`${B}\n${A}`, [], { ...values, referer: "https://page.example/list" });
    await opened.until("只用于 page.example 的设置暂不使用");
    expect(await sent(opened)).toEqual({ [A]: ["", ""], [B]: ["", ""] });
  });

  test("只有一个网站时照常带上，来源页在哪里都一样", async () => {
    const opened = await share(A, [], { ...values, referer: "https://page.example/list" });
    expect(await sent(opened)).toEqual({ [A]: ["sid=a", ""] });
  });
});

async function share(text: string, urls: readonly string[], more: Partial<CaptureRequest> = {}): Promise<Opened> {
  const opened = await openNewTask();
  await opened.app.host.send("capture", request(text, urls, more));
  await opened.app.waitFor("id:new-input");
  await settle(opened);
  return opened;
}

async function sent(opened: Opened): Promise<Record<string, unknown>> {
  await opened.app.press("id:new-start-button");
  await sheetGone(opened);
  return Object.fromEntries(
    opened.requests().flatMap(({ common, items }) => items.map(({ url }) => [url, [common.cookies ?? "", common.proxyUrl ?? ""]])),
  );
}

describe("面板里", () => {
  test("参数里有空格：整条链接都要", async () => {
    expect(await sent(await share(MOVIE, ["https://a.example/get?name=My"]))).toEqual({ [MOVIE]: ["", ""] });
  });

  test("cURL 命令：Cookie 与代理都带上", async () => {
    expect(await sent(await share(`curl '${A}' -b 'sid=1' -x '${PROXY}'`, [A]))).toEqual({ [A]: ["sid=1", PROXY] });
  });

  test("迅雷链接加普通链接：两条都在，Cookie 不发给别的网站", async () => {
    expect(await sent(await share(`${THUNDER}\n${A}`, [A], { cookies: "sid=a" }))).toEqual({ [A]: ["sid=a", ""], [B]: ["", ""] });
  });

  for (const [name, inText, given] of [
    ["写法相同", A, A],
    ["外壳给的编码过", "https://a.example/下载/1.zip", "https://a.example/%E4%B8%8B%E8%BD%BD/1.zip"],
  ] as const) {
    test(`以原文为准时，留着外壳给的文件名与大小：${name}`, async () => {
      const opened = await share(`curl '${inText}' -b 'sid=1'`, [], { links: [{ url: given, fileName: "报告.zip", size: 5 * 1024 * 1024 }] });
      expect([opened.says("报告.zip"), opened.says("5.0\u00a0MB") || opened.says("5\u00a0MB")]).toEqual([true, true]);
      await sent(opened);
      expect(opened.requests()[0]!.items[0]!.fileName).toBe("报告.zip");
    });
  }

  test("还有不支持的链接：写明原因", async () => {
    const opened = await share(`sftp://files.example/a.iso\n${A}`, [A]);
    expect(opened.says("不支持 sftp 链接")).toBe(true);
    expect(await sent(opened)).toEqual({ [A]: ["", ""] });
  });
});
