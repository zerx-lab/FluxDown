// 上一次没有成功的内容接着处理时，另一份草稿、批次里没有添加的链接都不能丢。
import { describe, expect, test } from "nsh/test";
import { BridgeError, type FakeHost, type PrefValue, sampleCapture } from "../../../bridge";
import { sampleTask } from "../../../bridge/fake/samples";
import { METHOD } from "../../../shared/protocol";
import { LINK, type Opened, openNewTask, openSheet, openWith, settle, sheetGone } from "./harness";

const A = "https://a.example/one.zip";
const B = "https://b.example/two.zip";
const OTHER = "https://files.example/other.zip";
const LIVING_ROOM = "7f3a91c2";

const input = ({ app }: Opened): string => app.value("id:new-input")?.trim() ?? "";

async function close(opened: Opened): Promise<void> {
  await opened.app.press("role:button[关闭] >> nth=0");
  await sheetGone(opened);
}

async function replaceInput(opened: Opened, text: string): Promise<void> {
  await opened.app.clear("id:new-input");
  await opened.app.paste("id:new-input", { text });
  await settle(opened);
}

async function pickHost({ app }: Opened, hostId: string): Promise<void> {
  await app.press("id:new-destination");
  await app.press(`id:destination-${hostId}`);
  await app.waitFor("id:destination-sheet", { state: "gone" });
  await app.waitUntil(() => app.enabled("id:new-start-button"));
}

async function toNas(text: string): Promise<Opened> {
  const opened = await openWith(text);
  await pickHost(opened, "nas");
  await settle(opened);
  return opened;
}

async function toDevice(text: string): Promise<Opened> {
  const opened = await openWith(text, {
    before: (fake) => fake.core().respond(METHOD.AGENT_LINK_DISPATCH, () => ({ taskId: "there" })),
  });
  const { app } = opened;
  await app.press("id:new-destination");
  await app.waitFor("id:destination-sheet");
  await app.press(`id:destination-link:${LIVING_ROOM}`);
  await app.press("id:destination-sheet >> role:button[关闭]");
  await app.waitFor("id:destination-sheet", { state: "gone" });
  await settle(opened);
  return opened;
}

/** 下一次 `call` 停住，放行后失败。 */
function failLater({ fake }: Opened, call: string, error: BridgeError): () => void {
  fake.fail(call, error);
  return fake.hold(call);
}

const refused = new BridgeError("conflict", "busy");
const offline = new BridgeError("unavailable", "offline");

/** 放行后等提示条并点「查看」。等待会推进时钟，提示条可能还没点到就过了 3 秒，所以先停住。 */
async function viewKept({ app }: Opened, release: () => void = () => {}): Promise<void> {
  app.clock!.pause();
  release();
  await app.waitFor("role:button[查看]");
  await app.press("role:button[查看]");
  app.clock!.resume();
  await app.waitFor("id:new-input");
}

describe("点「查看」接着处理没有成功的，另一份草稿还在", () => {
  const cases: readonly (readonly [name: string, text: string, open: (text: string) => Promise<Opened>, call: string, error: BridgeError])[] = [
    ["本机一条", A, openWith, METHOD.DAEMON_TASK_CREATE_MANY, refused],
    ["NAS 一条", A, toNas, "session.open", offline],
    ["NAS 两条", `${A}\n${B}`, toNas, "session.open", offline],
    ["发给设备", A, toDevice, METHOD.AGENT_LINK_DISPATCH, refused],
  ];
  for (const [name, text, open, call, error] of cases) {
    /** 等结果时关掉，又填了别的存成草稿，然后才失败，再点「查看」。 */
    const viewed = async (): Promise<Opened> => {
      const opened = await open(text);
      const release = failLater(opened, call, error);
      await opened.app.press("id:new-start-button");
      await close(opened);
      await openSheet(opened);
      await replaceInput(opened, OTHER);
      await close(opened);
      await viewKept(opened, release);
      await settle(opened);
      expect(input(opened)).toBe(text);
      return opened;
    };

    test(`${name}：再提交成功之后`, async () => {
      const opened = await viewed();
      await opened.app.waitUntil(() => opened.app.enabled("id:new-start-button"));
      await opened.app.press("id:new-start-button");
      await sheetGone(opened);
      await settle(opened);
      await openSheet(opened);
      expect(input(opened)).toBe(OTHER);
    });

    test(`${name}：什么都不改就关掉`, async () => {
      const opened = await viewed();
      await close(opened);
      await openSheet(opened);
      expect(input(opened)).toBe(OTHER);
    });
  }

  test("失败时新面板还空着，之后才填了别的", async () => {
    const opened = await openWith(A);
    const release = failLater(opened, METHOD.DAEMON_TASK_CREATE_MANY, refused);
    await opened.app.press("id:new-start-button");
    await close(opened);
    await openSheet(opened);
    await opened.app.clear("id:new-input");
    await settle(opened);
    release();
    await settle(opened);
    await opened.app.paste("id:new-input", { text: OTHER });
    await settle(opened);
    await close(opened);
    await viewKept(opened);
    await settle(opened);
    expect(input(opened)).toBe(A);
    await opened.app.press("id:new-start-button");
    await sheetGone(opened);
    await settle(opened);
    await openSheet(opened);
    expect(input(opened)).toBe(OTHER);
  });
});

describe("提交途中不能把以前批次的链接放回输入框", () => {
  /** 往 NAS 批量添加时应用重启；`before` 决定重启后能不能核对。 */
  async function interrupted(before: (fake: FakeHost) => void): Promise<Opened> {
    const first = await toNas(`${A}\n${B}`);
    first.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await first.app.press("id:new-start-button");
    await first.until("正在添加 0 / 2");
    await settle(first);
    const prefs: Record<string, PrefValue> = {};
    for (const { values } of first.fake.argsOf<{ values: Record<string, PrefValue | null> }>("prefs.set")) {
      for (const [key, value] of Object.entries(values)) {
        if (value === null) delete prefs[key];
        else prefs[key] = value;
      }
    }
    return openNewTask({ params: { prefs }, before });
  }

  test("「放回输入框」：提交成功、面板收起之后，没有添加的还能放回", async () => {
    let connect = () => {};
    const opened = await interrupted((fake) => {
      const openSession = fake.handlers["session.open"]!;
      const reachable = new Promise<void>((resolve) => {
        connect = resolve;
      });
      fake.handlers["session.open"] = async (args) => {
        if ((args as { hostId: string }).hostId === "nas") await reachable;
        return openSession(args);
      };
      fake.core("nas").daemon({ type: "tasksChanged", data: [sampleTask({ taskId: "there", url: A })] });
    });
    await openSheet(opened);
    connect();
    await opened.until("1 个链接没有添加");
    await opened.app.paste("id:new-input", { text: OTHER });
    await settle(opened);
    expect(opened.app.enabled("role:button[放回输入框]")).toBe(true);
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await opened.app.waitUntil(() => !opened.app.enabled("role:button[放回输入框]"));
    release();
    await sheetGone(opened);
    await settle(opened);
    await openSheetOnBatch(opened);
    await opened.app.press("role:button[放回输入框]");
    await opened.app.waitUntil(() => input(opened) === B);
  });

  test("「全部放回输入框」：有结果之后恢复", async () => {
    const opened = await interrupted((fake) => fake.fail("session.open:nas", offline, Number.POSITIVE_INFINITY));
    await openSheet(opened);
    await opened.app.waitFor("role:button[全部放回输入框]");
    await opened.app.paste("id:new-input", { text: OTHER });
    await settle(opened);
    expect(opened.app.enabled("role:button[全部放回输入框]")).toBe(true);
    const release = failLater(opened, METHOD.DAEMON_TASK_CREATE_MANY, refused);
    await opened.app.press("id:new-start-button");
    await opened.app.waitUntil(() => !opened.app.enabled("role:button[全部放回输入框]"));
    release();
    await opened.app.waitUntil(() => opened.app.enabled("role:button[全部放回输入框]"));
    expect(input(opened)).toBe(OTHER);
  });

  /** 有没有处理的结果时，打开的面板先显示它，没有输入框。 */
  async function openSheetOnBatch({ app }: Opened): Promise<void> {
    await app.press("role:button[新建下载]");
    await app.waitFor("role:button[放回输入框]");
  }
});

test("外部确认窗第一次没有回音、第二次还没连上：不说关掉就不会下载，回报可能已经送到", async () => {
  /** 主机建好了，但两次询问的答复都丢了。 */
  const losingAnswers = (fake: FakeHost): void => {
    let left = 2;
    const invoke = fake.handlers["core.invoke"]!;
    fake.handlers["core.invoke"] = async (params) => {
      const answer = await invoke(params);
      if ((params as { method: string }).method !== METHOD.DAEMON_TASK_CREATE_MANY || left === 0) return answer;
      left -= 1;
      throw Object.assign(new Error(JSON.stringify({ code: "timeout", message: "test", data: null })), { code: "ERR_NSH_HOST_ERROR" });
    };
  };
  const opened = await openNewTask({ params: { surface: "capture" }, before: losingAnswers });
  await opened.app.host.send("capture", sampleCapture({ id: "c1", links: [{ url: LINK, fileName: null, size: null }] }));
  await opened.app.waitFor("id:new-input");
  await pickHost(opened, "nas");
  await settle(opened);
  await opened.app.press("id:new-start-button");
  await opened.until("不确定是否已经添加");
  const release = opened.fake.hold("session.open");
  await opened.app.press("id:new-start-button");
  await opened.app.clock!.runFor(16_000);
  await opened.until("可以先关掉；之后再添加同一个链接时会先问清结果");
  expect(opened.says("就不会下载")).toBe(false);
  await close(opened);
  expect(opened.fake.argsOf<{ result: string }>("capture.done").map(({ result }) => result)).toEqual(["uncertain"]);
  release();
  await settle(opened);
  expect(opened.made("nas")).toBe(1);
});
