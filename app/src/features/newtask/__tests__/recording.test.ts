import { expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge";
import { METHOD } from "../../../shared/protocol";
import { LINK, type Opened, openNewTask, openSheet, openWith, settle, sheetGone } from "./harness";

const URL = "https://media.example/live[1-3].flv?sig=a%2Fb#stream";

async function enterRecording(opened: Opened, text = URL): Promise<void> {
  await openSheet(opened);
  await opened.app.press("id:new-record-flv");
  await opened.app.paste("id:new-input", { text });
  await settle(opened);
}

function noOrdinaryDownload(opened: Opened): void {
  expect(opened.fake.argsOf(METHOD.DAEMON_LINK_PROBE)).toEqual([]);
  expect(opened.fake.argsOf(METHOD.DAEMON_TASK_PREFLIGHT_CREATE)).toEqual([]);
  expect(opened.fake.argsOf(METHOD.DAEMON_TASK_CREATE)).toEqual([]);
  expect(opened.fake.argsOf(METHOD.DAEMON_TASK_CREATE_MANY)).toEqual([]);
}

test("explicit recording preserves the literal URL and bypasses download preflights", async () => {
  const opened = await openNewTask({ before: (fake) => fake.core("local").respond(METHOD.DAEMON_TASK_RECORD_FLV, () => ({ taskId: "live" })) });
  await enterRecording(opened);
  await opened.app.press("id:new-start-button");
  await sheetGone(opened);
  const args = opened.fake.argsOf(METHOD.DAEMON_TASK_RECORD_FLV);
  expect(args.length).toBe(1);
  expect(args[0]).toMatchObject({ request: { url: URL, segments: 1, checksum: "" } });
  noOrdinaryDownload(opened);
});

test("the form shows the name the recording is saved under, renamed or not", async () => {
  const opened = await openNewTask({ before: (fake) => fake.core("local").respond(METHOD.DAEMON_TASK_RECORD_FLV, () => ({ taskId: "live" })) });
  const { app, fake } = opened;
  await enterRecording(opened, "https://media.example/room42.flv");
  expect(app.texts("id:new-link").join(" ")).toContain("live.flv");
  expect(app.texts("id:new-link").join(" ")).not.toContain("room42");
  await app.press("id:new-rename");
  await app.clear("id:new-name");
  await app.type("id:new-name", "concert");
  await app.press("id:new-start-button");
  await sheetGone(opened);
  expect(fake.argsOf(METHOD.DAEMON_TASK_RECORD_FLV)[0]).toMatchObject({ request: { fileName: "concert.flv" } });
});

test("an older service refuses recording without falling back to normal download", async () => {
  const opened = await openNewTask({ before: (fake) => fake.core("local").respond(METHOD.DAEMON_TASK_RECORD_FLV, () => {
    throw new BridgeError("unsupported", "not implemented");
  }) });
  await enterRecording(opened);
  await opened.app.press("id:new-start-button");
  await opened.until("此下载服务不支持 HTTP-FLV 录制，请升级。");
  expect(opened.fake.argsOf(METHOD.DAEMON_TASK_RECORD_FLV).length).toBe(1);
  noOrdinaryDownload(opened);
});

test("an ambiguous recording receipt closes the form and warns against repeating it", async () => {
  const opened = await openNewTask({ before: (fake) => fake.core("local").respond(METHOD.DAEMON_TASK_RECORD_FLV, () => ({})) });
  await enterRecording(opened);
  await opened.app.press("id:new-start-button");
  await sheetGone(opened);
  await opened.until("录制可能已开始。请先检查任务列表，再决定是否重试。");
  expect(opened.fake.argsOf(METHOD.DAEMON_TASK_RECORD_FLV).length).toBe(1);
  noOrdinaryDownload(opened);
});

test("multiple or command-like recording URLs are not expanded or submitted", async () => {
  const opened = await openNewTask();
  await enterRecording(opened, `${URL}\nhttps://media.example/other.flv`);
  await opened.until("仅支持单个 HTTP(S) 直播直链");
  expect(opened.fake.argsOf(METHOD.DAEMON_TASK_RECORD_FLV)).toEqual([]);
  noOrdinaryDownload(opened);
});

test("recording clears and hides the start time and speed limit it cannot honour", async () => {
  const opened = await openWith(LINK, { before: (fake) => fake.core("local").respond(METHOD.DAEMON_TASK_RECORD_FLV, () => ({ taskId: "live" })) });
  const { app, fake } = opened;
  await app.press("id:new-options");
  await app.type("id:new-limit", "512");
  await app.press("id:new-start");
  await app.waitFor("id:task-schedule-sheet");
  await app.press("id:task-schedule-sheet >> text:1 小时后");
  await app.waitFor("id:task-schedule-sheet", { state: "gone" });
  expect(app.texts("id:new-options")[0]).toContain("已改 2 项");
  // Clearing only the text keeps the options; id:new-clear would reset them and hide the bug.
  await app.clear("id:new-input");
  await settle(opened);
  await app.press("id:new-record-flv");
  await app.paste("id:new-input", { text: URL });
  await settle(opened);
  // The options are still expanded, so the two missing rows are hidden rather than collapsed.
  await app.waitFor("id:new-insecure");
  await app.waitFor("id:new-limit", { state: "gone" });
  await app.waitFor("id:new-start", { state: "gone" });
  expect(app.texts("id:new-options")[0]).not.toContain("已改");
  await app.press("id:new-start-button");
  await sheetGone(opened);
  const args = fake.argsOf<{ request: { startPaused?: boolean } }>(METHOD.DAEMON_TASK_RECORD_FLV);
  expect(args.length).toBe(1);
  expect(args[0]!.request.startPaused ?? false).toBe(false);
  expect(fake.argsOf(METHOD.DAEMON_TASK_EDIT)).toEqual([]);
});
