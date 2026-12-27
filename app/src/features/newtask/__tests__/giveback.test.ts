// 批量里没有添加的放回表单：去处、目录与选项照提交时恢复，不悄悄改投。
import { describe, expect, test } from "nsh/test";
import type { FakeHost, PrefValue } from "../../../bridge";
import { type DaemonCreateTasksParams, METHOD } from "../../../shared/protocol";
import { folderSheetAt } from "../../../shell/__tests__/harness";
import { type Opened, type OpenOptions, openNewTask, openSheet, openWith, settle, sheetGone } from "./harness";

const A = "https://a.example/1.zip";
const B = "https://a.example/2.zip";
const C = "https://c.example/3.zip";
const MOVIES = "/storage/emulated/0/Movies";

/** `refused` 里的链接第一次被主机拒绝；`received` 是收到的全部请求。 */
function refusing(hostId: string, refused: Set<string>, received: DaemonCreateTasksParams[]): NonNullable<OpenOptions["before"]> {
  return (fake) => {
    folderSheetAt(MOVIES)(fake);
    fake.core(hostId).respond(METHOD.DAEMON_TASK_CREATE_MANY, (raw) => {
      const params = raw as DaemonCreateTasksParams;
      received.push(params);
      return {
        results: params.items.map(({ url }) =>
          refused.delete(url) ? { error: { code: "invalidArgument", retryable: false } } : { taskId: `t-${url}` },
        ),
      };
    });
  };
}

const input = ({ app }: Opened): string | null => app.value("id:new-input");

async function close(opened: Opened): Promise<void> {
  await opened.app.press("role:button[关闭] >> nth=0");
  await sheetGone(opened);
}

/** 有没处理完的批次时，打开的面板先显示它。 */
async function openOnBatch({ app }: Opened): Promise<void> {
  await app.press("role:button[新建下载]");
  await app.waitFor("id:batch-return");
}

async function pickHost({ app }: Opened, hostId: string): Promise<void> {
  await app.press("id:new-destination");
  await app.press(`id:destination-${hostId}`);
  await app.waitFor("id:destination-sheet", { state: "gone" });
  await app.waitUntil(() => app.enabled("id:new-start-button"));
}

async function fillOptions({ app }: Opened): Promise<void> {
  await app.press("id:new-options");
  await app.waitFor("id:new-cookies");
  await app.type("id:new-cookies", "sid=secret");
  await app.type("id:new-referrer", "https://a.example/list");
}

/** 点开始后马上关掉面板，等提示里说有没添加的，再打开它。 */
async function submitAndLeave(opened: Opened): Promise<void> {
  const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
  await opened.app.press("id:new-start-button");
  await opened.until("正在添加");
  await close(opened);
  release();
  await opened.until("没有添加到");
}

/** 应用重启：存下的偏好还在，内存里的都没有了。 */
function restart({ fake }: Opened, before: (fake: FakeHost) => void): Promise<Opened> {
  const prefs: Record<string, PrefValue> = {};
  for (const { values } of fake.argsOf<{ values: Record<string, PrefValue | null> }>("prefs.set")) {
    for (const [key, value] of Object.entries(values)) {
      if (value === null) delete prefs[key];
      else prefs[key] = value;
    }
  }
  return openNewTask({ params: { prefs }, before });
}

test("关掉面板后有一条失败：放回时目录、Cookie 与来源页都还在，只剩没有添加的", async () => {
  const received: DaemonCreateTasksParams[] = [];
  const opened = await openWith(`${A}\n${B}`, { before: refusing("local", new Set([B]), received) });
  const { app } = opened;
  await app.press("id:new-location");
  await app.press("role:button[选择其他文件夹]");
  await app.press("id:folder-choose");
  await settle(opened);
  await fillOptions(opened);
  await submitAndLeave(opened);
  await app.press("role:button[查看]");
  await app.press("id:batch-return");
  await app.waitFor("id:new-input");
  await settle(opened);
  expect(input(opened)).toBe(B);
  await app.press("id:new-start-button");
  await sheetGone(opened);
  const { common, items } = received.at(-1)!;
  expect(items.map(({ url }) => url)).toEqual([B]);
  expect([common.saveDir, common.cookies, common.referrer]).toEqual([MOVIES, "sid=secret", "https://a.example/list"]);
  // 处理完就没有了，再打开是空的。
  await openSheet(opened);
  expect(app.shows("id:batch-status")).toBe(false);
});

describe("表单里已有别的内容，原来发往另一台主机", () => {
  async function failedOnNas(received: DaemonCreateTasksParams[]): Promise<Opened> {
    const opened = await openWith(`${A}\n${B}`, { before: refusing("nas", new Set([B]), received) });
    await pickHost(opened, "nas");
    await submitAndLeave(opened);
    // 提示还在时先填别的内容，再从提示打开。
    await opened.app.press("role:button[查看]");
    await opened.app.waitFor("id:batch-return");
    await close(opened);
    await opened.app.press("role:button[带链接新建]");
    await opened.app.waitFor("id:new-input");
    await opened.app.clock!.runFor(2000);
    await close(opened);
    await openOnBatch(opened);
    return opened;
  }
  const given = "https://files.example/given.iso";

  test("先问；单独打开时仍发往原来的主机，现在填的留在草稿", async () => {
    const received: DaemonCreateTasksParams[] = [];
    const opened = await failedOnNas(received);
    let asked = "";
    opened.app.onDialog((dialog) => {
      asked = JSON.stringify(dialog);
      return "单独打开";
    });
    await opened.app.press("id:batch-return");
    await opened.app.waitFor("id:new-input");
    await settle(opened);
    expect(asked).toContain("书房 NAS");
    expect(input(opened)).toBe(B);
    await opened.app.waitUntil(() => opened.app.enabled("id:new-start-button"));
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    expect(received.at(-1)!.items.map(({ url }) => url)).toEqual([B]);
    expect(opened.requests("local")).toEqual([]);
    await openSheet(opened);
    expect(input(opened)).toBe(given);
  });

  test("单独打开后又关掉：没有添加的还能再放回", async () => {
    const opened = await failedOnNas([]);
    opened.app.onDialog(() => "单独打开");
    await opened.app.press("id:batch-return");
    await opened.app.waitFor("id:new-input");
    await settle(opened);
    await close(opened);
    await openOnBatch(opened);
  });

  test("单独打开两条，补了 Cookie 再提交，途中关掉：成功的那条不再放回", async () => {
    const received: DaemonCreateTasksParams[] = [];
    const refused = new Set([A, C]);
    const opened = await openWith(`${A}\n${C}`, { before: refusing("nas", refused, received) });
    const { app } = opened;
    await pickHost(opened, "nas");
    await submitAndLeave(opened);
    await app.press("role:button[查看]");
    await app.waitFor("id:batch-return");
    await close(opened);
    await app.press("role:button[带链接新建]");
    await app.waitFor("id:new-input");
    await app.clock!.runFor(2000);
    await close(opened);
    await openOnBatch(opened);
    app.onDialog(() => "单独打开");
    await app.press("id:batch-return");
    await app.waitFor("id:new-input");
    await app.paste("id:new-input", { text: `\ncurl '${A}' -b 'sid=a'` });
    await settle(opened);
    await app.waitUntil(() => app.enabled("id:new-start-button"));
    refused.add(C);
    received.length = 0;
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await app.press("id:new-start-button");
    await close(opened);
    release();
    await app.waitUntil(() => received.length === 2);
    await settle(opened);
    await openOnBatch(opened);
    expect(opened.says("1 个链接没有添加")).toBe(true);
    await app.press("id:batch-return");
    await app.waitFor("id:new-input");
    await settle(opened);
    expect(input(opened)).toBe(C);
  });

  test("选放在一起：接在后面，都按现在的去处", async () => {
    const opened = await failedOnNas([]);
    opened.app.onDialog(() => "放在一起");
    await opened.app.press("id:batch-return");
    await opened.app.waitFor("id:new-input");
    expect(input(opened)).toBe(`${given}\n${B}`);
    expect(opened.app.texts("id:new-destination").join()).toContain("本机");
  });

  test("取消：什么也不变", async () => {
    const opened = await failedOnNas([]);
    opened.app.onDialog(() => "取消");
    await opened.app.press("id:batch-return");
    await settle(opened);
    expect(opened.app.shows("id:batch-return")).toBe(true);
  });
});

test("应用重启后找回：主机与来源页还在，写明 Cookie 要重新填，本机记录里没有它", async () => {
  const first = await openWith(`${A}\n${B}`, { before: refusing("nas", new Set([B]), []) });
  await pickHost(first, "nas");
  await fillOptions(first);
  await submitAndLeave(first);
  expect(JSON.stringify(first.fake.argsOf("prefs.set"))).not.toContain("secret");

  const received: DaemonCreateTasksParams[] = [];
  const opened = await restart(first, refusing("nas", new Set(), received));
  await openOnBatch(opened);
  await opened.app.press("id:batch-return");
  await opened.app.waitFor("id:new-input");
  await settle(opened);
  expect(opened.says("应用重启后没有保留：Cookie")).toBe(true);
  expect(input(opened)).toBe(B);
  await opened.app.waitUntil(() => opened.app.enabled("id:new-start-button"));
  await opened.app.press("id:new-start-button");
  await sheetGone(opened);
  expect(received.map(({ common }) => [common.referrer, common.cookies ?? ""])).toEqual([["https://a.example/list", ""]]);
});

test("一起提交的链接各用各的选项：每一条都带着自己的 Cookie 与校验值", async () => {
  const hash = "0123456789abcdef0123456789abcdef";
  const opened = await openNewTask();
  await openSheet(opened);
  for (const text of [`curl '${A}' -b 'sid=a'`, `curl '${B}' -b 'sid=a'`, `curl '${C}' -b 'sid=c'`, `https://d.example/4.zip\n  checksum=md5=${hash}`]) {
    await opened.app.paste("id:new-input", { text: `\n${text}` });
    await settle(opened);
  }
  await opened.app.press("id:new-start-button");
  await sheetGone(opened);
  const sent = opened.requests().flatMap(({ common, items }) => items.map(({ url, checksum }) => [url, common.cookies ?? "", checksum ?? ""]));
  expect(sent.sort()).toEqual([
    [A, "sid=a", ""],
    [B, "sid=a", ""],
    [C, "sid=c", ""],
    ["https://d.example/4.zip", "", `md5=${hash}`],
  ]);
});
