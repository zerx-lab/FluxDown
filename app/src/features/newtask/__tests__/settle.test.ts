import { describe, expect, test } from "nsh/test";
import { BridgeError, type CaptureRequest, sampleCapture } from "../../../bridge";
import { METHOD } from "../../../shared/protocol";
import { LINK, type Opened, type OpenOptions, openNewTask, settle, sheetGone } from "./harness";

const links = (count: number) => Array.from({ length: count }, (_, index) => ({ url: `${LINK}?part=${index}`, fileName: null, size: null }));

async function capture(request: Partial<CaptureRequest>, options: OpenOptions = {}): Promise<Opened> {
  const opened = await openNewTask(options);
  await opened.app.host.send("capture", sampleCapture({ id: "c1", ...request }));
  await opened.app.waitFor("id:new-input");
  await settle(opened);
  return opened;
}

const results = ({ fake }: Opened) => fake.argsOf<{ id: string; result: string }>("capture.done");

describe("回报外部唤起的结果", () => {
  for (const count of [1, 3]) {
    test(`${count} 个链接很快就添加好：回报已创建`, async () => {
      const opened = await capture({ links: links(count) });
      await opened.app.press("id:new-start-button");
      await sheetGone(opened);
      expect(opened.made()).toBe(count);
      expect(results(opened)).toEqual([{ id: "c1", result: "created" }]);
    });
  }

  test("外部确认窗里没有成功：原因写在面板里，关掉按放弃回报（#1244）", async () => {
    const opened = await capture({ links: links(1) }, { params: { surface: "capture" } });
    opened.fake.fail(METHOD.DAEMON_TASK_CREATE_MANY, new BridgeError("conflict", "busy"), Number.POSITIVE_INFINITY);
    await opened.app.press("id:new-start-button");
    await opened.app.waitFor("id:new-reason");
    expect(opened.app.value("id:new-input")).toContain(LINK);
    expect(results(opened)).toEqual([]);
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    expect(results(opened)).toEqual([{ id: "c1", result: "dismissed" }]);
  });

  test("主机没有回应就先关掉：回报失败，种子文件还能再用；成功后补一句", async () => {
    const opened = await capture({ links: links(1) });
    const release = opened.fake.hold(METHOD.DAEMON_TASK_CREATE_MANY);
    await opened.app.press("id:new-start-button");
    await opened.app.press("role:button[关闭]");
    await sheetGone(opened);
    expect(results(opened)).toEqual([{ id: "c1", result: "failed" }]);
    release();
    await opened.app.waitUntil(() => opened.made() === 1);
    await opened.until("高亮新任务");
  });
});
