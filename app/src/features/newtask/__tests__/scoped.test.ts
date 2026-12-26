// 登录信息属于谁：只发给原来的网站，链接没了就清掉；草稿恢复后也一样。
import { describe, expect, test } from "nsh/test";
import { type CaptureRequest, sampleCapture } from "../../../bridge";
import { type DaemonCreateTasksParams, METHOD } from "../../../shared/protocol";
import { proxyWithoutLogin, withoutPasswords } from "../options/model";
import { siteKey } from "../options/scoped";
import { LINK, type Opened, openNewTask, type OpenOptions, openSheet, openWith, settle, sheetGone } from "./harness";

const A = "https://a.example/1.zip";
const A2 = "https://a.example/2.zip";
const B = "https://b.example/3.zip";
const CURL_A = `curl '${A}' -H 'Authorization: Bearer token-a' -H 'Referer: https://a.example/' -b 'sid=a'`;

async function add(opened: Opened, text: string): Promise<void> {
  await opened.app.paste("id:new-input", { text });
  await settle(opened);
}

async function start(opened: Opened): Promise<void> {
  await opened.app.press("id:new-start-button");
  await sheetGone(opened);
}

async function close(opened: Opened): Promise<void> {
  // 面板里的说明也有「关闭」，排在后面。
  await opened.app.press("role:button[关闭] >> nth=0");
  await sheetGone(opened);
  await opened.app.clock!.runFor(2000);
}

/** 每个链接实际收到的请求信息。 */
function sent(opened: Opened): Record<string, { cookies: string; user: string; checksum: string; referrer: string; headers: readonly string[] }> {
  return Object.fromEntries(
    opened.requests().flatMap(({ common, items }) =>
      items.map(({ url, checksum = "" }) => [
        url,
        {
          cookies: common.cookies ?? "",
          user: common.httpUser ?? "",
          checksum,
          referrer: common.referrer ?? "",
          headers: Object.keys(common.headers ?? {}),
        },
      ]),
    ),
  );
}

const NOTHING = { cookies: "", user: "", checksum: "", referrer: "", headers: [] };

/** 最后一次写进偏好的草稿，用来模拟应用重启。 */
function savedDraft(opened: Opened): Record<string, string> {
  const writes = opened.fake.argsOf<{ values: Record<string, string> }>("prefs.set").map(({ values }) => values["mobile.draft.newtask"]);
  return { "mobile.draft.newtask": writes.findLast((value) => value !== undefined)! };
}

describe("登录信息只属于原来的网站", () => {
  test("删光 A 站的命令再粘贴 B 站的链接：B 什么也收不到，并说明不再使用", async () => {
    const opened = await openWith(CURL_A);
    await opened.app.clear("id:new-input");
    await add(opened, B);
    await opened.until("只用于 a.example 的设置暂不使用");
    await start(opened);
    expect(sent(opened)).toEqual({ [B]: NOTHING });
  });

  test("没有停顿就换成 B 站的链接，也不会发给 B", async () => {
    const opened = await openWith(CURL_A);
    await opened.app.clear("id:new-input");
    await opened.app.paste("id:new-input", { text: B });
    await opened.app.waitUntil(() => opened.app.enabled("id:new-start-button"));
    await start(opened);
    expect(sent(opened)).toEqual({ [B]: NOTHING });
  });

  test("外部唤起带着 Cookie，再粘一条别的网站的链接：只有原来的带上", async () => {
    const opened = await openNewTask();
    const request: CaptureRequest = sampleCapture({ id: "c1", links: [{ url: A, fileName: null, size: null }], cookies: "sid=a", referer: null, headers: {} });
    await opened.app.host.send("capture", request);
    await opened.app.waitFor("id:new-input");
    await settle(opened);
    await add(opened, `\n${B}`);
    await opened.until("登录信息只发给 a.example");
    await start(opened);
    expect(sent(opened)[A]!.cookies).toBe("sid=a");
    expect(sent(opened)[B]!.cookies).toBe("");
  });

  test("给 A 填的账号与校验值，移除 A 之后不会给 B", async () => {
    const opened = await openWith(A);
    const { app } = opened;
    await app.press("id:new-options");
    await app.type("id:new-checksum", "d41d8cd98f00b204e9800998ecf8427e");
    await app.type("id:new-user", "me");
    await app.type("id:new-password", "pw");
    await add(opened, `\n${B}`);
    await app.press("role:button[移除「1.zip」]");
    await settle(opened);
    expect(app.value("id:new-input")).toBe(B);
    expect(app.value("id:new-user")).toBe("");
    expect(app.value("id:new-checksum")).toBe("");
    await start(opened);
    expect(sent(opened)).toEqual({ [B]: NOTHING });
  });

  test("只有 B 没有添加、留在表单里：再提交时不带 A 的账号、Cookie 与校验值", async () => {
    let refuse = true;
    const received: string[] = [];
    const opened = await openWith(A, {
      before: (fake) =>
        fake.core().respond(METHOD.DAEMON_TASK_CREATE_MANY, (raw) => {
          const { common, items } = raw as DaemonCreateTasksParams;
          const results = items.map(({ url, checksum }) => {
            received.push(JSON.stringify([url, common.cookies ?? "", common.httpUser ?? "", common.httpPassword ?? "", checksum ?? ""]));
            if (url === B && refuse) return { error: { code: "invalidArgument", retryable: false } };
            return { taskId: `t-${url}` };
          });
          return { results };
        }),
    });
    const { app } = opened;
    await app.press("id:new-options");
    await app.type("id:new-cookies", "sid=a");
    await app.type("id:new-checksum", "d41d8cd98f00b204e9800998ecf8427e");
    await app.type("id:new-user", "me");
    await app.type("id:new-password", "pw");
    await add(opened, `\n${B}`);
    await app.press("id:new-start-button");
    await app.waitUntil(() => app.value("id:new-input") === B);
    expect(received.find((line) => line.includes(A))).toContain('"sid=a","me","pw"');
    refuse = false;
    received.length = 0;
    await settle(opened);
    await start(opened);
    expect(received).toEqual([JSON.stringify([B, "", "", "", ""])]);
  });

  test("两条 cURL 各带 Cookie：同一网站的也各用各的", async () => {
    const opened = await openWith([`curl '${A}' -b 'sid=1'`, `curl '${A2}' -b 'sid=2'`, `curl '${B}' -b 'sid=3'`].join("\n"));
    await start(opened);
    const requests = sent(opened);
    expect([A, A2, B].map((url) => requests[url]!.cookies)).toEqual(["sid=1", "sid=2", "sid=3"]);
  });

  test("同一网站的多条链接共用；移走原来那条，另一条还能用", async () => {
    const opened = await openWith(`${CURL_A}\n${A2}`);
    await opened.app.press("role:button[移除「1.zip」]");
    await settle(opened);
    expect(opened.says("设置暂不使用")).toBe(false);
    await start(opened);
    expect(Object.keys(sent(opened))).toEqual([A2]);
    expect(sent(opened)[A2]).toMatchObject({ cookies: "sid=a", headers: ["Authorization"] });
  });

  test("多条链接时亲手填的发给全部", async () => {
    const opened = await openWith(`${A}\n${B}`);
    await opened.app.press("id:new-options");
    await opened.app.type("id:new-cookies", "sid=mine");
    expect(opened.app.shows("id:new-option-limits")).toBe(false);
    await start(opened);
    expect([sent(opened)[A]!.cookies, sent(opened)[B]!.cookies]).toEqual(["sid=mine", "sid=mine"]);
  });

  test("命令带来的代理和忽略证书只用于它自己的链接", async () => {
    const opened = await openWith(`curl '${A}' -k -x 'http://127.0.0.1:7890'\n${A2}`);
    await opened.until("只用于 a.example");
    await start(opened);
    const used = Object.fromEntries(opened.requests().flatMap(({ common, items }) => items.map(({ url }) => [url, [common.proxyUrl ?? "", common.ignoreTlsErrors ?? false]])));
    expect(used).toEqual({ [A]: ["http://127.0.0.1:7890", true], [A2]: ["", false] });
  });

  test("协议、主机与端口都相同才是同一网站", () => {
    expect(siteKey("https://A.example:443/x")).toBe(siteKey("https://a.example/y?z"));
    expect(siteKey("https://me:pw@a.example/x")).toBe(siteKey("https://a.example/"));
    for (const other of ["http://a.example/", "https://a.example:8443/", "https://b.a.example/", "https://b.example\\@a.example/", "https://b.example/@a.example/"]) {
      expect(siteKey(other)).not.toBe(siteKey("https://a.example/"));
    }
  });
});

describe("命令里的编号范围", () => {
  const RANGE = "https://a.example/f[1-2].zip";
  const urls = ["https://a.example/f1.zip", "https://a.example/f2.zip"];

  test("展开的每一条都带上 Cookie、代理和忽略证书", async () => {
    const opened = await openWith(`curl '${RANGE}' -b 'sid=a' -k -x 'http://127.0.0.1:7890'\n${B}`);
    await opened.until("登录信息只发给 a.example");
    expect(opened.says("链接已不在")).toBe(false);
    await start(opened);
    const used = opened.requests().flatMap(({ common, items }) => items.map(({ url }) => [url, common.cookies ?? "", common.proxyUrl ?? "", common.ignoreTlsErrors ?? false]));
    expect(used.sort()).toEqual([...urls.map((url) => [url, "sid=a", "http://127.0.0.1:7890", true]), [B, "", "", false]]);
  });

  test("没有 Cookie 时代理照样带上，不误说链接已不在", async () => {
    const opened = await openWith(`curl '${RANGE}' -x 'http://127.0.0.1:7890'`);
    expect(opened.says("链接已不在")).toBe(false);
    await start(opened);
    expect(opened.requests().map(({ common }) => common.proxyUrl)).toEqual(["http://127.0.0.1:7890"]);
  });

  const PROXY = "http://127.0.0.1:7890";
  const TOO_MANY = "https://a.example/f[1-5000].zip";
  const change = async (opened: Opened, text: string) => {
    await opened.app.clear("id:new-input");
    await add(opened, text);
  };
  const routes = (opened: Opened) =>
    opened
      .requests()
      .flatMap(({ common, items }) => items.map(({ url }) => [url, common.cookies ?? "", common.proxyUrl ?? "", common.ignoreTlsErrors ?? false]))
      .sort();

  test("范围太大、改小之后：每一条仍带上 Cookie、代理和忽略证书", async () => {
    const opened = await openWith(`curl '${TOO_MANY}' -b 'sid=a' -k -x '${PROXY}'`);
    await opened.app.clock!.runFor(2000);
    expect(opened.says("数字范围太大")).toBe(true);
    expect(opened.says("链接已不在")).toBe(false);
    await change(opened, "https://a.example/f[1-4000].zip");
    await change(opened, RANGE);
    expect(opened.says("链接已不在")).toBe(false);
    await start(opened);
    expect(routes(opened)).toEqual(urls.map((url) => [url, "sid=a", PROXY, true]));
  });

  test("没有超过上限的范围改大：新增的几条也走命令的代理", async () => {
    const opened = await openWith(`curl '${RANGE}' -x '${PROXY}'`);
    await change(opened, "https://a.example/f[1-3].zip");
    await start(opened);
    expect(routes(opened)).toEqual([1, 2, 3].map((n) => [`https://a.example/f${n}.zip`, "", PROXY, false]));
  });

  test("改小时文件名也换了：不用命令的代理，并写明", async () => {
    const opened = await openWith(`curl '${TOO_MANY}' -k -x '${PROXY}'`);
    await change(opened, "https://a.example/g[1-2].zip");
    await opened.until("只用于 a.example 的设置暂不使用：代理");
    await start(opened);
    expect(routes(opened)).toEqual([1, 2].map((n) => [`https://a.example/g${n}.zip`, "", "", false]));
  });

  test("范围太大时关掉面板，草稿恢复后改小：代理还在", async () => {
    const first = await openWith(`curl '${TOO_MANY}' -k -x '${PROXY}'`);
    await close(first);
    const opened = await openNewTask({ params: { prefs: savedDraft(first) } });
    await openSheet(opened);
    await settle(opened);
    await change(opened, RANGE);
    await start(opened);
    expect(routes(opened)).toEqual(urls.map((url) => [url, "", PROXY, true]));
  });

  test("同一网站的两条命令：改小后各用各的 Cookie", async () => {
    const opened = await openWith(`curl '${TOO_MANY}' -b 'sid=1' -x '${PROXY}'\ncurl '${A}' -b 'sid=2'`);
    await change(opened, `${RANGE}\n${A}`);
    await start(opened);
    expect(routes(opened)).toEqual([[A, "sid=2", "", false], ...urls.map((url) => [url, "sid=1", PROXY, false])]);
  });

  test("改小到一条再填校验值：代理和忽略证书不丢", async () => {
    const opened = await openWith(`curl '${TOO_MANY}' -k -x '${PROXY}'`);
    await change(opened, "https://a.example/f[1-1].zip");
    await opened.app.press("id:new-options");
    await opened.app.type("id:new-checksum", "d41d8cd98f00b204e9800998ecf8427e");
    await start(opened);
    expect(routes(opened)).toEqual([[urls[0], "", PROXY, true]]);
  });
});

describe("改网址", () => {
  const replaceWith = async (opened: Opened, text: string) => {
    await opened.app.clear("id:new-input");
    await add(opened, text);
  };

  test("命令带 Cookie 和代理，只改路径：Cookie 还在，写明代理不再使用", async () => {
    const opened = await openWith(`curl '${A}' -b 'sid=a' -x 'http://127.0.0.1:7890'`);
    await replaceWith(opened, A2);
    await opened.until("只用于 a.example 的设置暂不使用：代理");
    await start(opened);
    expect(sent(opened)[A2]!.cookies).toBe("sid=a");
    expect(opened.requests()[0]!.common.proxyUrl ?? "").toBe("");
  });

  test("换成别的网站，过一阵再改回来：Cookie 和代理都回来，期间不给别的网站", async () => {
    const opened = await openWith(`curl '${A}' -b 'sid=a' -x 'http://127.0.0.1:7890'`);
    const { app } = opened;
    await replaceWith(opened, B);
    await opened.until("只用于 a.example 的设置暂不使用");
    await app.press("id:new-options");
    expect(app.value("id:new-cookies")).toBe("");
    await app.clock!.runFor(5000);
    await replaceWith(opened, `${A}\n${B}`);
    expect(opened.says("设置暂不使用")).toBe(false);
    await start(opened);
    const used = Object.fromEntries(opened.requests().flatMap(({ common, items }) => items.map(({ url }) => [url, [common.cookies ?? "", common.proxyUrl ?? ""]])));
    expect(used).toEqual({ [A]: ["sid=a", "http://127.0.0.1:7890"], [B]: ["", ""] });
  });

  test("留着的值不进草稿，关掉面板就没有了", async () => {
    const opened = await openWith(`curl '${A}' -b 'sid=LEAK' -u 'kept-user:LEAK' -e 'https://a.example/kept-page'`);
    await replaceWith(opened, B);
    await close(opened);
    const writes = JSON.stringify(savedDraft(opened));
    expect(writes).toContain(B);
    for (const kept of ["LEAK", "kept-user", "kept-page"]) expect(writes).not.toContain(kept);
    await openSheet(opened);
    await settle(opened);
    await replaceWith(opened, A);
    await start(opened);
    expect(sent(opened)).toEqual({ [A]: NOTHING });
  });
});

describe("多个网站共用的框", () => {
  const BOTH = `curl '${A}' -b 'sid=1' -e 'https://a.example/' -H 'X-Key: 1'\ncurl '${B}' -b 'sid=2' -e 'https://b.example/' -H 'X-Key: 2'`;
  const used = (opened: Opened) =>
    Object.fromEntries(
      opened.requests().flatMap(({ common, items }) => items.map(({ url }) => [url, [common.cookies, common.referrer, common.headers?.["X-Key"]]])),
    );

  test("各项填了又清空：各网站恢复原来的值", async () => {
    const opened = await openWith(BOTH);
    const { app } = opened;
    await app.press("id:new-options");
    for (const id of ["id:new-cookies", "id:new-referrer", "id:new-headers"]) {
      expect([id, app.value(id)]).toEqual([id, ""]);
      await app.type(id, "x");
      await app.clear(id);
    }
    await start(opened);
    expect(used(opened)).toEqual({ [A]: ["sid=1", "https://a.example/", "1"], [B]: ["sid=2", "https://b.example/", "2"] });
  });

  test("填好之后再加别的网站：新网站收不到", async () => {
    const opened = await openWith(BOTH);
    await opened.app.press("id:new-options");
    await opened.app.type("id:new-cookies", "sid=mine");
    const other = "https://c.example/4.zip";
    await add(opened, `\n${other}`);
    await start(opened);
    expect([A, B, other].map((url) => sent(opened)[url]!.cookies)).toEqual(["sid=mine", "sid=mine", ""]);
  });

  test("全部链接本来就相同的值，清空就是不要了", async () => {
    const opened = await openWith(`curl '${A}' -b 'sid=1'\ncurl '${B}' -b 'sid=1'`);
    await opened.app.press("id:new-options");
    await opened.app.clear("id:new-cookies");
    await start(opened);
    expect([A, B].map((url) => sent(opened)[url]!.cookies)).toEqual(["", ""]);
  });
});

describe("草稿", () => {
  test("恢复之后登录信息的归属不变，Cookie、密码与请求头没有明文存下", async () => {
    const first = await openWith(`curl '${A}' -b 'sid=secret' -u 'me:secret' -H 'X-Token: secret' -e 'https://a.example/list'\n${B}`);
    await close(first);
    const prefs = savedDraft(first);
    expect(JSON.stringify(prefs)).not.toContain("secret");

    const opened = await openNewTask({ params: { prefs } });
    await openSheet(opened);
    await settle(opened);
    expect(opened.says("Cookie、请求头和密码不存入草稿")).toBe(true);
    await start(opened);
    expect(sent(opened)[A]).toMatchObject({ user: "me", referrer: "https://a.example/list" });
    expect(sent(opened)[B]).toEqual(NOTHING);
  });

  for (const [name, text] of [
    ["密码里有 @", "https://bob:p@ssLEAK@a.example/1.zip"],
    ["用户名的位置是令牌", "https://LEAK@a.example/1.zip"],
    ["来源页里有密码", `curl '${A}' -e 'https://bob:p@ssLEAK@a.example/list'`],
    ["代理里有令牌", `curl '${A}' -x 'http://LEAK@127.0.0.1:7890'`],
  ] as const) {
    test(`网址里的登录信息不进草稿，恢复时说明：${name}`, async () => {
      const first = await openWith(text);
      await close(first);
      expect(JSON.stringify(first.fake.argsOf("prefs.set"))).not.toContain("LEAK");
      const opened = await openNewTask({ params: { prefs: savedDraft(first) } });
      await openSheet(opened);
      await settle(opened);
      expect(opened.app.value("id:new-input")).toBe(A);
      expect(opened.says("Cookie、请求头和密码不存入草稿")).toBe(true);
    });
  }

  test("只去掉主机名之前的部分，路径与参数里的 @ 不动", () => {
    for (const url of ["https://a.example/@me/1.zip", "https://a.example?mail=me@b.example", "https://a.example/1.zip me@b.example"]) {
      expect(withoutPasswords(url)).toBe(url);
    }
    expect(withoutPasswords("https://u:p@a.example/x?from=https://T@b.example/y")).toBe("https://a.example/x?from=https://b.example/y");
    expect(["u:p@127.0.0.1:80", "socks5://u:p/w@127.0.0.1:80", "http://127.0.0.1:80"].map(proxyWithoutLogin)).toEqual([
      "127.0.0.1:80",
      "socks5://127.0.0.1:80",
      "http://127.0.0.1:80",
    ]);
  });

  for (const [name, command] of [
    ["能下载的命令", `curl '${A}' -b 'sid=LEAK' -H 'Authorization: Bearer LEAK' -u 'me:LEAK'`],
    ["带 --data 的命令", `curl '${A}' -b 'sid=LEAK' -H 'Authorization: Bearer LEAK' -u 'me:LEAK' --data 'pin=LEAK'`],
  ] as const) {
    test(`长内容换成更短的命令：写过的草稿里都没有登录信息（${name}）`, async () => {
      const opened = await openWith(`https://a.example/${"long/".repeat(80)}1.zip`);
      await opened.app.clear("id:new-input");
      await opened.app.paste("id:new-input", { text: command });
      await settle(opened);
      await close(opened);
      const writes = JSON.stringify(opened.fake.argsOf("prefs.set"));
      expect(writes).toContain(A);
      expect(writes).not.toContain("LEAK");
    });
  }

  test("原来的主机已移除：目录、分类与队列用实际去处的默认值，并写明", async () => {
    const draft = { version: 1, text: LINK, destination: ["host:gone"], saveDir: "/volume1/movies", category: { kind: "none" }, queueId: "q-gone", options: {}, trimmed: false };
    // 草稿在偏好里的写法以应用自己写的为准，只换内容。
    const probe = await openWith(LINK);
    await close(probe);
    const [value] = Object.values(savedDraft(probe));
    const prefs = { "mobile.draft.newtask": typeof value === "string" ? JSON.stringify(draft) : (draft as unknown as string) };
    const opened = await openNewTask({ params: { prefs } });
    await openSheet(opened);
    await settle(opened);
    await opened.until("原来选的主机已移除");
    expect(opened.says("/volume1/movies")).toBe(false);
    await start(opened);
    expect(opened.requests()[0]!.common.saveDir).not.toBe("/volume1/movies");
    expect(opened.requests()[0]!.common.queueId).not.toBe("q-gone");
  });

  test("重启后写明哪些本地文件要重新选择，选好或清空后不再提", async () => {
    const options: OpenOptions = {
      before: (fake) => {
        fake.handlers["files.pickTorrents"] = async () => ({ files: [{ token: "k1", name: "ubuntu.torrent", size: 2048 }] });
      },
    };
    const first = await openNewTask(options);
    await openSheet(first);
    await first.app.press("id:new-source-torrent");
    await first.until("ubuntu.torrent");
    await close(first);

    const opened = await openNewTask({ ...options, params: { prefs: savedDraft(first) } });
    await openSheet(opened);
    await opened.until("这些文件要重新选择：ubuntu.torrent");
    await opened.app.press("id:new-source-torrent");
    await opened.app.waitUntil(() => !opened.says("要重新选择"));
  });
});
