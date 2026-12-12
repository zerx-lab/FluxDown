import { afterEach, beforeEach, describe, expect, test, vi } from "bun:test";
import type { NmhPortLike } from "./nmh-dedicated";
import { createSharedChannel } from "./nmh-shared";

interface FakePort extends NmhPortLike {
  sent: Array<{ action: string; msg_id: number }>;
  disconnected: boolean;
  failNextPost: boolean;
  reason?: string;
  /** 中继按 msg_id 应答。 */
  reply(action: string, fields?: Record<string, unknown>, occurrence?: number): void;
  /** 浏览器侧断开（NMH 进程退出）。 */
  drop(): void;
}

function harness() {
  const ports: FakePort[] = [];
  const channel = createSharedChannel({
    connect() {
      const messageListeners: Array<(message: unknown) => void> = [];
      const disconnectListeners: Array<() => void> = [];
      const port: FakePort = {
        sent: [],
        disconnected: false,
        failNextPost: false,
        postMessage(message) {
          if (port.failNextPost) throw new Error("post failed before write");
          port.sent.push(message as { action: string; msg_id: number });
        },
        disconnect() {
          port.disconnected = true;
        },
        onMessage: { addListener: (listener) => void messageListeners.push(listener) },
        onDisconnect: { addListener: (listener) => void disconnectListeners.push(listener) },
        reply(action, fields = {}, occurrence = 0) {
          const message = port.sent.filter((m) => m.action === action)[occurrence];
          if (!message) throw new Error(`no ${action} sent`);
          for (const listener of messageListeners) listener({ success: true, ...fields, msg_id: message.msg_id });
        },
        drop() {
          for (const listener of disconnectListeners) listener();
        },
      };
      ports.push(port);
      return port;
    },
    disconnectReason: (port) => (port as FakePort).reason,
    record: () => {},
  });
  return { ports, channel };
}

describe("shared NMH channel", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  test("uses the real 13-second capture receipt even with a poll queued behind it", async () => {
    const { ports, channel } = harness();
    const download = channel.sendWithRetry("download", { url: "https://example.test/file" });
    const poll = channel.send("tasks", {}, 3_000);
    vi.advanceTimersByTime(13_000);
    expect(await poll).toMatchObject({ message: "timeout" });
    const receipt = { transactionIds: ["slow"] };
    ports[0].reply("download", { data: receipt });
    expect(await download).toMatchObject({ success: true, data: receipt });
    expect(ports[0].disconnected).toBe(false);
    expect(ports.flatMap((port) => port.sent.map((message) => message.action))).toEqual(["download", "tasks"]);
  });

  test("keeps both receipts for queued 10-second batches after cold startup", async () => {
    const { ports, channel } = harness();
    const first = channel.sendWithRetry("batch_download", { items: ["first"] });
    const second = channel.sendWithRetry("batch_download", { items: ["second"] });
    vi.advanceTimersByTime(10_000 + 10_000);
    ports[0].reply("batch_download", { data: { taskIds: ["first"] } });
    vi.advanceTimersByTime(10_000);
    ports[0].reply("batch_download", { data: { taskIds: ["second"] } }, 1);
    expect(await first).toMatchObject({ success: true, data: { taskIds: ["first"] } });
    expect(await second).toMatchObject({ success: true, data: { taskIds: ["second"] } });
  });

  test("bounds an unanswered capture without retrying it", async () => {
    const { ports, channel } = harness();
    const download = channel.sendWithRetry("download", {});
    vi.advanceTimersByTime(35_000);
    expect(await download).toMatchObject({ success: false, delivery: "uncertain", message: "timeout" });
    expect(ports.flatMap((port) => port.sent.map((message) => message.action))).toEqual(["download"]);
  });

  test("a live replacement host does not prove receipt of a disconnected batch", async () => {
    const { ports, channel } = harness();
    const batch = channel.sendWithRetry("batch_download", {});
    ports[0].drop();
    expect(await batch).toMatchObject({ success: false, delivery: "uncertain", message: "port disconnected" });
    const ping = channel.sendWithRetry("ping", {});
    ports[1].reply("ping");
    expect(await ping).toMatchObject({ success: true });
    expect(ports.flatMap((port) => port.sent.map((message) => message.action))).toEqual(["batch_download", "ping"]);
  });

  test.each([
    "app_not_running",
    "native_delivery_uncertain",
    "daemon capture create failed: Unavailable",
  ])("does not replay ambiguous downstream failure %s", async (message) => {
    const { ports, channel } = harness();
    const batch = channel.sendWithRetry("batch_download", {});
    ports[0].reply("batch_download", { success: false, message });
    expect(await batch).toMatchObject({ success: false, delivery: "uncertain" });
    expect(ports.flatMap((port) => port.sent.map((frame) => frame.action))).toEqual(["batch_download"]);
  });

  test("retries an explicit no-delivery response without disconnecting another pending capture", async () => {
    const { ports, channel } = harness();
    const first = channel.sendWithRetry("download", {});
    const second = channel.sendWithRetry("batch_download", {});
    const port = ports[0];
    port.reply("download", { success: false, message: "native_request_not_delivered" });
    await Promise.resolve();
    port.reply("batch_download", { data: { transactionIds: ["second"] } });
    port.reply("download", { data: { transactionIds: ["first"] } }, 1);
    expect(await first).toMatchObject({ success: true, data: { transactionIds: ["first"] } });
    expect(await second).toMatchObject({ success: true, data: { transactionIds: ["second"] } });
  });

  test("an asynchronous browser launch rejection reports no delivery", async () => {
    const { ports, channel } = harness();
    const download = channel.sendWithRetry("download", {});
    ports[0].reason = "Specified native messaging host not found.";
    ports[0].drop();
    await Promise.resolve();
    ports[1].reason = "Specified native messaging host not found.";
    ports[1].drop();
    expect(await download).toMatchObject({ success: false, delivery: "not_delivered" });
  });

  test("an unwritten post can retry once on a fresh port", async () => {
    const { ports, channel } = harness();
    const ping = channel.send("ping", {}, 1_000);
    ports[0].reply("ping");
    await ping;
    ports[0].failNextPost = true;
    const download = channel.sendWithRetry("download", {});
    await Promise.resolve();
    ports[1].reply("download", { data: { taskIds: ["written-once"] } });
    expect(await download).toMatchObject({ success: true, data: { taskIds: ["written-once"] } });
    expect(ports[0].sent.map((message) => message.action)).toEqual(["ping"]);
  });

  test("a request stuck at the head of the serial queue recycles the port, so later requests reach a fresh host", async () => {
    const { ports, channel } = harness();
    const stuck = channel.send("capabilities", {}, 20);
    const queued = channel.send("tasks", {}, 5_000);

    vi.advanceTimersByTime(20);
    expect(await stuck).toMatchObject({ success: false, message: "timeout" });
    // 排在卡死请求后面的请求不再空等自己的时限。
    expect(await queued).toMatchObject({ success: false, message: "port disconnected" });
    expect(ports[0].disconnected).toBe(true);

    const next = channel.send("ping", {}, 1_000);
    expect(ports).toHaveLength(2);
    ports[1].reply("ping");
    expect(await next).toMatchObject({ success: true });
  });

  test("a request that only timed out behind a legitimately slow request keeps the port", async () => {
    const { ports, channel } = harness();
    const slow = channel.send("sniff_rules", {}, 1_000);
    const short = channel.send("tasks", {}, 20);

    vi.advanceTimersByTime(20);
    expect(await short).toMatchObject({ success: false, message: "timeout" });
    expect(ports[0].disconnected).toBe(false);

    ports[0].reply("sniff_rules");
    expect(await slow).toMatchObject({ success: true });
    // 超时请求的迟到应答按序出队，后续请求继续用同一连接。
    ports[0].reply("tasks");
    const after = channel.send("ping", {}, 1_000);
    expect(ports).toHaveLength(1);
    ports[0].reply("ping");
    expect(await after).toMatchObject({ success: true });
  });

  test("a late disconnect of a recycled port does not fail requests on the new port", async () => {
    const { ports, channel } = harness();
    const stuck = channel.send("capabilities", {}, 20);
    vi.advanceTimersByTime(20);
    expect(await stuck).toMatchObject({ message: "timeout" });

    const fresh = channel.send("ping", {}, 1_000);
    ports[0].drop();
    ports[1].reply("ping");
    expect(await fresh).toMatchObject({ success: true });
  });
});
