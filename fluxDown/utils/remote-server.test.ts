import { expect, spyOn, test } from "bun:test";
import {
  REMOTE_MANAGEMENT_UNAVAILABLE,
  remoteCaptureStatus,
  remoteListTasks,
  remoteRemoveTask,
  remoteSendBatchDownloadRequest,
  remoteSendDownloadRequest,
  remoteVerify,
} from "./remote-server";

const config = { remoteUrl: "https://fluxdown.invalid/proxy", remoteToken: "example-key" };

test("remote admission preserves receipts for single and structured batch requests", async () => {
  const item = { url: "https://downloads.invalid/report", method: "POST", headers: { "X-Report": "one" } };
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ success: true, data: { transactionIds: ["capture-1"] } }))
    .mockResolvedValueOnce(Response.json({ success: true, data: { transactionIds: ["capture-2", "capture-3"] } }));
  try {
    expect((await remoteSendDownloadRequest(item, config)).data).toEqual({ transactionIds: ["capture-1"] });
    const items = [item, { url: "https://downloads.invalid/video", audioUrl: "https://downloads.invalid/audio" }];
    expect((await remoteSendBatchDownloadRequest(items, config)).data).toEqual({
      transactionIds: ["capture-2", "capture-3"],
    });
    expect(fetch.mock.calls[1]?.[0]).toBe(`${config.remoteUrl}/download/batch`);
    expect(JSON.parse(String(fetch.mock.calls[1]?.[1]?.body))).toEqual({ items });
  } finally {
    fetch.mockRestore();
  }
});

test("remote capture status polls the admitting server without following redirects", async () => {
  const data = { statuses: { "capture-1": "pending", missing: "unknown" } };
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ success: true, data }));
  try {
    const transactionIds = ["capture-1", "missing"];
    expect(await remoteCaptureStatus(transactionIds, config)).toMatchObject({ success: true, data });
    const [url, init] = fetch.mock.calls[0]!;
    expect(url).toBe(`${config.remoteUrl}/download/status`);
    const headers = new Headers(init?.headers);
    expect(headers.get("X-FluxDown-Client")).toBe("extension");
    expect(headers.get("X-FluxDown-Token")).toBe(config.remoteToken);
    expect(init?.redirect).toBe("error");
    expect(JSON.parse(String(init?.body))).toEqual({ transactionIds });
  } finally {
    fetch.mockRestore();
  }
});

test("remote admission distinguishes ambiguous delivery from a definite refusal", async () => {
  const request = { url: "https://downloads.invalid/report" };
  const fetch = spyOn(globalThis, "fetch")
    .mockRejectedValueOnce(new Error("connection reset"))
    .mockResolvedValueOnce(new Response(null, { status: 502 }))
    .mockResolvedValueOnce(new Response("<html></html>"))
    .mockResolvedValueOnce(Response.json({ success: false, code: "capture_rejected" }, { status: 401 }))
    .mockResolvedValueOnce(Response.json({ success: true, message: "download accepted" }));
  try {
    for (let n = 0; n < 3; n += 1) {
      expect(await remoteSendDownloadRequest(request, config)).toMatchObject({
        success: false,
        deliveryUncertain: true,
      });
    }
    expect(await remoteSendDownloadRequest(request, config)).toEqual({
      success: false,
      message: "remote_auth_failed",
    });
    expect(await remoteSendDownloadRequest(request, config)).toMatchObject({ success: true });
  } finally {
    fetch.mockRestore();
  }
});

test("unmarked proxy errors never authorize replay, even on authentication failures", async () => {
  const item = { url: "https://downloads.invalid/report" };
  const fetch = spyOn(globalThis, "fetch");
  try {
    for (const status of [400, 401, 403, 404]) {
      fetch.mockResolvedValueOnce(Response.json({ success: false, message: "edge error" }, { status }))
        .mockResolvedValueOnce(Response.json({ success: false, code: "capture_rejected" }, { status }));
      expect(await remoteSendDownloadRequest(item, config)).toMatchObject({ success: false, deliveryUncertain: true });
      const refused = await remoteSendBatchDownloadRequest([item], config);
      expect(refused.success).toBe(false);
      expect(refused.deliveryUncertain).toBeUndefined();
    }
  } finally {
    fetch.mockRestore();
  }
});

test("legacy refusal markers still distinguish an unmarked HTTP 503 from confirmed refusal", async () => {
  const request = { url: "https://downloads.invalid/report" };
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(new Response("Service unavailable", { status: 503 }))
    .mockResolvedValueOnce(Response.json({ success: false, message: "queue full" }, { status: 503 }))
    .mockResolvedValueOnce(Response.json({ success: false, data: { rejected: 1 } }, { status: 503 }))
    .mockResolvedValueOnce(Response.json({ success: false, code: "queue_full" }, { status: 503 }))
    .mockResolvedValueOnce(Response.json({ success: false, code: "queue_full" }, { status: 502 }));
  try {
    expect(await remoteSendDownloadRequest(request, config)).toMatchObject({ success: false, deliveryUncertain: true });
    expect(await remoteSendDownloadRequest(request, config)).toMatchObject({ success: false, deliveryUncertain: true });
    expect(await remoteSendDownloadRequest(request, config)).toMatchObject({ success: false, deliveryUncertain: true });
    expect(await remoteSendDownloadRequest(request, config)).toEqual({ success: false, message: "HTTP 503" });
    expect(await remoteSendBatchDownloadRequest([request], config)).toMatchObject({ success: false, deliveryUncertain: true });
  } finally {
    fetch.mockRestore();
  }
});

test("remote task polling exposes current progress but not unrelated server fields", async () => {
  const task = {
    taskId: "task-1", fileName: "example.bin", status: 1, createdAt: "1",
    totalBytes: 100, downloadedBytes: 20,
  };
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json([{ ...task, saveDir: "/srv/downloads" }]))
    .mockResolvedValueOnce(Response.json([{ ...task, downloadedBytes: 70 }]));
  try {
    expect((await remoteListTasks(config))[0]).toMatchObject(task);
    const [updated] = await remoteListTasks(config);
    expect(updated?.downloadedBytes).toBe(70);
    expect(updated).not.toHaveProperty("saveDir");
    expect(fetch.mock.calls[0]?.[0]).toBe(`${config.remoteUrl}/api/v1/tasks`);
    const options = fetch.mock.calls[0]?.[1];
    expect(new Headers(options?.headers).get("X-FluxDown-Token")).toBe(config.remoteToken);
    expect(options?.redirect).toBe("error");
  } finally {
    fetch.mockRestore();
  }
});

test("remote removal addresses the exact task and preserves downloaded files", async () => {
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ success: true }))
    .mockResolvedValueOnce(Response.json({ success: false }, { status: 404 }));
  try {
    expect(await remoteRemoveTask(config, "task-1")).toBe(true);
    expect(fetch.mock.calls[0]?.[0]).toBe(`${config.remoteUrl}/api/v1/tasks/task-1?deleteFiles=false`);
    expect(fetch.mock.calls[0]?.[1]?.method).toBe("DELETE");
    await expect(remoteRemoveTask(config, "task-1")).rejects.toThrow("HTTP 404");
  } finally {
    fetch.mockRestore();
  }
});

test("connection test reports management unavailable without blocking download takeover", async () => {
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ app: "FluxDown" }))
    .mockResolvedValueOnce(new Response(null, { status: 404 }));
  try {
    expect(await remoteVerify(config)).toMatchObject({
      success: true,
      message: REMOTE_MANAGEMENT_UNAVAILABLE,
    });
  } finally {
    fetch.mockRestore();
  }
});

test("task list distinguishes an unavailable management API from other failures", async () => {
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(new Response(null, { status: 404 }))
    .mockResolvedValueOnce(new Response(null, { status: 500 }));
  try {
    await expect(remoteListTasks(config)).rejects.toThrow("remote_management_unavailable");
    await expect(remoteListTasks(config)).rejects.toThrow("HTTP 500");
  } finally {
    fetch.mockRestore();
  }
});

test("connection test keeps takeover available on management API 5xx or non-JSON 200", async () => {
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ app: "FluxDown" }))
    .mockResolvedValueOnce(new Response(null, { status: 502 }))
    .mockResolvedValueOnce(Response.json({ app: "FluxDown" }))
    .mockResolvedValueOnce(new Response("<html></html>", { status: 200 }))
    .mockResolvedValueOnce(Response.json({ app: "FluxDown" }))
    .mockResolvedValueOnce(new Response(null, { status: 401 }));
  try {
    expect(await remoteVerify(config)).toMatchObject({ success: true, message: REMOTE_MANAGEMENT_UNAVAILABLE });
    expect(await remoteVerify(config)).toMatchObject({ success: true, message: REMOTE_MANAGEMENT_UNAVAILABLE });
    expect(await remoteVerify(config)).toMatchObject({ success: false, message: "remote_auth_failed" });
  } finally {
    fetch.mockRestore();
  }
});
