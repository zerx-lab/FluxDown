import { afterEach, describe, expect, test, vi } from "bun:test";
import { cancelBeforeFilenameResolution } from "./download-cancellation";

function harness(options: { stateAfterCancel?: string; cancelFails?: boolean; searchFails?: boolean } = {}) {
  let state = options.stateAfterCancel;
  const events: string[] = [];
  const cancellation = Promise.withResolvers<void>();
  const run = cancelBeforeFilenameResolution(
    7,
    () => {
      events.push("cancel");
      return options.cancelFails ? Promise.reject(new Error("download disappeared")) : cancellation.promise;
    },
    async () => {
      events.push("erase");
      return [];
    },
    () => events.push("suggest"),
    async () => {
      events.push("state");
      if (options.searchFails) throw new Error("download state unavailable");
      return state;
    },
  );
  return { events, run, settleCancel: () => cancellation.resolve(), setState: (next: string) => { state = next; } };
}

/** 只推进微任务（状态查询回调），不依赖真实时间。 */
async function microtasks(): Promise<void> {
  for (let i = 0; i < 5; i++) await Promise.resolve();
}

afterEach(() => vi.useRealTimers());

describe("cancelBeforeFilenameResolution", () => {
  test("never suggests for a download the cancel already stopped", async () => {
    const h = harness({ stateAfterCancel: "interrupted" });
    h.settleCancel();

    await expect(h.run).resolves.toBe(true);
    await microtasks();
    expect(h.events).toEqual(["cancel", "state", "erase"]);
  });

  test("releases the filename pipeline before the cancel reply and waits for interruption", async () => {
    vi.useFakeTimers();
    const h = harness({ stateAfterCancel: "in_progress" });

    await microtasks();
    expect(h.events).toEqual(["cancel", "state", "suggest"]);
    h.settleCancel();
    await microtasks();
    expect(h.events).toEqual(["cancel", "state", "suggest", "state"]);
    h.setState("interrupted");
    vi.advanceTimersByTime(50);
    await expect(h.run).resolves.toBe(true);
    expect(h.events).toEqual(["cancel", "state", "suggest", "state", "state", "erase"]);
  });

  test.each([
    { stateAfterCancel: "in_progress" },
    { stateAfterCancel: undefined },
    { searchFails: true },
  ])("expires without erasing when interruption remains unconfirmed (%p)", async (options) => {
    vi.useFakeTimers();
    const h = harness(options);
    h.settleCancel();
    await microtasks();
    vi.advanceTimersByTime(1_000);
    await expect(h.run).resolves.toBe(false);
    expect(h.events.filter((event) => event === "suggest")).toEqual(["suggest"]);
    expect(h.events).not.toContain("erase");
  });

  test("releases an unreadable filename pipeline within the polling deadline", async () => {
    vi.useFakeTimers();
    const events: string[] = [];
    const state = Promise.withResolvers<string>();
    const result = cancelBeforeFilenameResolution(
      7, async () => {}, async () => events.push("erase"),
      () => events.push("suggest"), () => state.promise,
    );
    vi.advanceTimersByTime(1_000);
    await expect(result).resolves.toBe(false);
    state.resolve("interrupted");
    await microtasks();
    expect(events).toEqual(["suggest"]);
  });

  test("a completed item is not claimed or erased even if cancel resolves", async () => {
    const h = harness({ stateAfterCancel: "complete" });
    h.settleCancel();
    await expect(h.run).resolves.toBe(false);
    expect(h.events).toEqual(["cancel", "state"]);
  });

  test("does not claim a failed cancellation and releases an in-progress download", async () => {
    const h = harness({ cancelFails: true, stateAfterCancel: "in_progress" });

    await expect(h.run).resolves.toBe(false);
    await microtasks();
    expect(h.events).toEqual(["cancel", "state", "suggest"]);
  });
});
