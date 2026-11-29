import { describe, expect, test } from "bun:test";
import { createCancellationDeduper, createSendDeduper } from "./send-dedupe";

type Outcome = { success: boolean; id?: number };

function setup(windowMs = 3000) {
  let clock = 1_000;
  const deduper = createSendDeduper<Outcome>(windowMs, () => clock);
  let calls = 0;
  const send = (outcome: Outcome) => () => {
    calls += 1;
    return Promise.resolve(outcome);
  };
  return { deduper, send, calls: () => calls, advance: (ms: number) => (clock += ms) };
}

describe("createSendDeduper", () => {
  test("发送进行中的同 key 请求复用同一次发送", async () => {
    const { deduper } = setup();
    const slow = Promise.withResolvers<Outcome>();
    const first = deduper.run("u", () => slow.promise);
    const second = deduper.run("u", () => {
      throw new Error("不应再发送");
    });
    expect(first.reused).toBe(false);
    expect(second.reused).toBe(true);
    slow.resolve({ success: true, id: 1 });
    expect(await second.promise).toEqual({ success: true, id: 1 });
  });

  test("成功后窗口内复用结果，窗口过后重新发送", async () => {
    const { deduper, send, calls, advance } = setup(3000);
    await deduper.run("u", send({ success: true, id: 1 })).promise;
    advance(2999);
    const within = deduper.run("u", send({ success: true, id: 2 }));
    expect(within.reused).toBe(true);
    expect(await within.promise).toEqual({ success: true, id: 1 });

    advance(1);
    const after = deduper.run("u", send({ success: true, id: 3 }));
    expect(after.reused).toBe(false);
    expect(await after.promise).toEqual({ success: true, id: 3 });
    expect(calls()).toBe(2);
  });

  test("失败结果不缓存：落定后可重试", async () => {
    const { deduper, send, calls } = setup();
    expect((await deduper.run("u", send({ success: false })).promise).success).toBe(false);
    const retry = deduper.run("u", send({ success: true, id: 2 }));
    expect(retry.reused).toBe(false);
    expect((await retry.promise).success).toBe(true);
    expect(calls()).toBe(2);
  });

  test("发送抛错不缓存", async () => {
    const { deduper, send } = setup();
    await expect(deduper.run("u", () => Promise.reject(new Error("boom"))).promise).rejects.toThrow("boom");
    const retry = deduper.run("u", send({ success: true }));
    expect(retry.reused).toBe(false);
    expect((await retry.promise).success).toBe(true);
  });

  test("不同 key 互不影响", async () => {
    const { deduper, send, calls } = setup();
    await deduper.run("a", send({ success: true })).promise;
    const other = deduper.run("b", send({ success: true }));
    expect(other.reused).toBe(false);
    await other.promise;
    expect(calls()).toBe(2);
  });
});

describe("createCancellationDeduper", () => {
  const notOwner = async () => { throw new Error("unexpected capture owner"); };

  test("最早绑定项取消失败仍不阻塞后来成功项，全部失败时释放事务", async () => {
    const deduper = createCancellationDeduper(3000);
    const slowCancellation = Promise.withResolvers<boolean>();
    const first = deduper.run("post", () => slowCancellation.promise, notOwner);
    let count = 0;
    expect(await deduper.run("post", async () => true, async () => { count++; })).toBe(true);
    slowCancellation.resolve(false);
    expect(await first).toBe(false);
    expect(count).toBe(1);

    expect(await deduper.run("retry", async () => false, notOwner)).toBe(false);
    const failure = new Error("cancel failed");
    await expect(deduper.run("retry", async () => { throw failure; }, notOwner)).rejects.toBe(failure);
    expect(deduper.has("retry")).toBe(false);
    expect(await deduper.run("retry", async () => true, async () => { count++; })).toBe(true);
    expect(count).toBe(2);
  });

  test("落定窗口过期也不会撤销取消前已绑定的共享结果", async () => {
    let clock = 1000;
    const deduper = createCancellationDeduper(3000, () => clock);
    const slowCancellation = Promise.withResolvers<boolean>();
    const failure = new Error("capture failed");
    const first = deduper.run("post", async () => true, async () => { throw failure; });
    const second = deduper.run("post", () => slowCancellation.promise, notOwner);
    await expect(first).rejects.toBe(failure);
    expect(deduper.has("post")).toBe(true);
    clock += 3000;
    expect(deduper.has("post")).toBe(false);
    slowCancellation.resolve(true);
    await expect(second).rejects.toBe(failure);
  });
});
