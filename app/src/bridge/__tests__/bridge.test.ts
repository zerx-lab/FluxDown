import { describe, expect, test } from "nsh/test";
import { dispatchSequentially } from "../../shared/links";
import { RpcError } from "../../shared/reducer";
import { BridgeError, createBridge, createFakeHost, isCancelled } from "..";

const failureOf = (request: Promise<unknown>): Promise<unknown> => request.catch((error: unknown) => error);

describe("错误还原", () => {
  test("外壳的失败带着错误码与附加信息回来", async () => {
    const fake = createFakeHost();
    const { native } = createBridge(fake.port);
    fake.fail("hosts.add", new BridgeError("authRequired", "access key rejected", { reason: "x" }));
    const error = await failureOf(native.hosts.add({ name: "NAS", endpoint: "nas:17800", accessKey: "k" }));
    expect(error instanceof BridgeError && [error.code, error.message, error.data]).toEqual([
      "authRequired",
      "access key rejected",
      { reason: "x" },
    ]);
  });

  test("协议调用的失败是 RpcError，保留冲突时的新修订号", async () => {
    const fake = createFakeHost();
    const { native } = createBridge(fake.port);
    const { sessionId } = await native.session.open({ hostId: "local" });
    const { revision } = fake.core().snapshot.daemon.config;
    const request = { expectedRevision: revision + 5, values: { log_max_size_mb: "20" } };
    const error = await failureOf(native.core.invoke({ sessionId, method: "daemon.config.patch", params: request }));
    expect(error instanceof RpcError && error.is("conflict")).toBe(true);
    expect(error instanceof RpcError && error.revision).toBe(revision);
  });

  test("逐条投递时，确定没有送达的算失败，说不准的不算", async () => {
    const fake = createFakeHost();
    const { native } = createBridge(fake.port);
    const { sessionId } = await native.session.open({ hostId: "local" });
    const refusals: Record<string, BridgeError> = {
      refused: new BridgeError("internal", "device rejected the request", { dispatchNotDelivered: true }),
      unknown: new BridgeError("internal", "no receipt"),
    };
    fake.core().respond("agent.remote.dispatch", (params) => {
      const { url } = params as { url: string };
      const refusal = refusals[url];
      if (refusal !== undefined) throw refusal;
      return "task-1";
    });
    const outcome = await dispatchSequentially(
      ["refused", "unknown", "fine"],
      (url) => native.core.invoke<string>({ sessionId, method: "agent.remote.dispatch", params: { url } }),
      new AbortController().signal,
      () => {},
    );
    expect(outcome.failed.map(({ item }) => item)).toEqual(["refused"]);
    expect([outcome.ok, outcome.uncertain, outcome.unsent]).toEqual([1, ["unknown"], []]);
  });

  test("用户取消与真正的失败分得开", async () => {
    expect(isCancelled(new BridgeError("cancelled", "picker closed"))).toBe(true);
    expect(isCancelled(new BridgeError("ioError", "disk full"))).toBe(false);
  });
});
