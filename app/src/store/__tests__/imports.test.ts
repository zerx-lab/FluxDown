import { describe, expect, test } from "nsh/test";
import type { ImportUpdate } from "../../bridge";
import { countUpdates, settle, storeOn } from "./harness";

const progress = (done: number): ImportUpdate => ({ kind: "progress", progress: { total: 9, done, failed: 0, retry: null } });

const finished = (succeeded: number): ImportUpdate => ({
  kind: "finished",
  summary: {
    total: 9,
    succeeded,
    failed: 9 - succeeded,
    notSubmitted: 0,
    cancelled: false,
    firstError: null,
    unfinished: [],
  },
});

describe("批量导入", () => {
  test("结果留到确认为止，新打开的会话也能找回", async () => {
    const { fake, session } = storeOn();
    await session.start();
    fake.core("nas").updateImport("i1", finished(8));
    const target = await session.openTarget("nas", { own: true });
    expect(target.importIds()).toEqual(["i1"]);
    expect(target.importUpdate("i1")).toEqual(finished(8));
    await target.importAck("i1");
    expect([target.importIds(), target.importUpdate("i1")]).toEqual([[], undefined]);
    await target.close();

    const again = await session.openTarget("nas", { own: true });
    expect(again.importIds()).toEqual([]);
  });

  test("还在进行时确认不起作用；编号名单只在增减时更新", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const updates = countUpdates(() => session.importIds());
    fake.core().updateImport("i1", progress(1));
    fake.core().updateImport("i1", progress(2));
    await session.importAck("i1");
    expect(session.importUpdate("i1")).toEqual(progress(2));
    expect([session.importIds(), updates()]).toEqual([["i1"], 1]);
  });

  test("同一主机的会话共用：一条确认后，另一条晚到的推送不再列出它", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const core = fake.core();
    const target = await session.openTarget("local", { own: true });
    core.updateImport("i1", finished(9));
    core.updateImport("i1", progress(3));
    expect(session.importUpdate("i1")).toEqual(finished(9));
    await target.importAck("i1");
    core.updateImport("i1", finished(9));
    expect([session.importIds(), target.importIds()]).toEqual([[], []]);
  });

  test("会话全部关闭后，没有结果的导入不再列出，有结果的留着", async () => {
    const { fake, session } = storeOn();
    await session.start();
    const target = await session.openTarget("nas", { own: true });
    fake.core("nas").updateImport("running", progress(1));
    fake.core("nas").updateImport("done", finished(9));
    expect(target.importIds()).toEqual(["running", "done"]);
    await target.close();
    await settle();
    expect(target.importIds()).toEqual(["done"]);
  });
});
