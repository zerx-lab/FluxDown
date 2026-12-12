import { expect, spyOn, test } from "bun:test";
import {
  REMOTE_MANAGEMENT_UNAVAILABLE,
  remoteListTasks,
  remoteRemoveTask,
  remoteSendBatchPreservingAudio,
  remoteSendDownloadRequest,
  remoteVerify,
} from "./remote-server";

const config = { remoteUrl: "https://fluxdown.invalid/proxy", remoteToken: "example-key" };

test("a single remote capture can be acknowledged with an uncertain outcome", async () => {
  const data = { dispatchedCount: 0, failedCount: 0, uncertainCount: 1 };
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ success: true, message: "download accepted", data }))
    .mockResolvedValueOnce(Response.json({ success: true, message: "download accepted" }));
  try {
    const request = { url: "https://example.com/file" };
    expect(await remoteSendDownloadRequest(request, config)).toEqual({
      success: true, message: "download accepted", data,
    });
    expect(await remoteSendDownloadRequest(request, config)).toEqual({
      success: true, message: "download accepted",
    });
    expect(fetch.mock.calls.map(([url]) => url)).toEqual(Array(2).fill(`${config.remoteUrl}/download`));
  } finally {
    fetch.mockRestore();
  }
});

test("a gateway timeout is not proof that the capture was rejected", async () => {
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(new Response("Gateway Timeout", { status: 504 }));
  try {
    expect(await remoteSendDownloadRequest({ url: "https://example.com/file" }, config)).toMatchObject({
      success: false, delivery: "uncertain",
    });
    expect(fetch).toHaveBeenCalledTimes(1);
  } finally {
    fetch.mockRestore();
  }
});

test("mixed remote batch fan-out merges per-request receipts without replaying acknowledged items", async () => {
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({
      success: true, data: { dispatchedCount: 0, failedCount: 1, uncertainCount: 0, pendingCount: 1 },
    }))
    .mockResolvedValueOnce(Response.json({
      success: true, data: { dispatchedCount: 0, failedCount: 0, uncertainCount: 1 },
    }))
    .mockResolvedValueOnce(Response.json({ success: false, message: "unsupported" }, { status: 400 }))
    .mockRejectedValueOnce(new Error("connection closed"));
  const items = [
    { url: "https://example.com/file-a" },
    { url: "https://example.com/file-b" },
    { url: "https://example.com/video", audioUrl: "https://example.com/audio" },
    { url: "https://example.com/unsupported", filename: "unsupported.bin" },
    { url: "https://example.com/unknown", filename: "unknown.bin" },
  ];
  try {
    expect(await remoteSendBatchPreservingAudio(items, config)).toEqual({
      success: true,
      message: "3/5 items sent (2 failed)",
      data: { dispatchedCount: 0, failedCount: 2, uncertainCount: 2, pendingCount: 1 },
    });
    expect(fetch.mock.calls.map(([url, options]) => [url, JSON.parse(String(options?.body))])).toEqual([
      [`${config.remoteUrl}/download/batch`, { items: items.slice(0, 2) }],
      [`${config.remoteUrl}/download`, items[2]],
      [`${config.remoteUrl}/download`, items[3]],
      [`${config.remoteUrl}/download`, items[4]],
    ]);
  } finally {
    fetch.mockRestore();
  }
});

test("remote fan-out preserves each capture directory and does not replay a lost batch receipt", async () => {
  const items = [
    { url: "https://example.com/a.zip", saveDir: "/first", routingHints: { pageReferrer: true, contextUnknown: true } },
    { url: "https://example.com/b.zip", saveDir: "/second" },
  ];
  const fetch = spyOn(globalThis, "fetch")
    .mockRejectedValueOnce(new Error("first response lost"))
    .mockRejectedValueOnce(new Error("second response lost"));
  try {
    expect(await remoteSendBatchPreservingAudio(items, config)).toMatchObject({
      success: true,
      data: { dispatchedCount: 0, failedCount: 0, uncertainCount: 2 },
    });
    expect(fetch.mock.calls.map(([url, options]) => [url, JSON.parse(String(options?.body))])).toEqual(
      items.map((item) => [`${config.remoteUrl}/download`, item]),
    );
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
