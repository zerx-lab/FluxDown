// `nsh test src/ui`：在手机宽度上解析一个网页、下载一个格式、转换一个文件。`main.ts` 用内存代替。
import { expect, open, test } from "nsh/test";
import type { State } from "../shared";

const params = {
  mode: "app",
  identity: "fluxdown@media-tools",
  view: "media",
  taskId: null,
  locale: "en",
  theme: { revision: 1, dark: false, tokens: {} },
  closable: false,
  routes: [],
  privileged: false,
};

function setup(initial: Partial<State>, failures: Record<string, string> = {}) {
  let state: State = { ffmpeg: true, ytdlp: true, media: [], jobs: [], lookup: null, downloads: 0, ...initial };
  const calls: { name: string; args: unknown }[] = [];
  const toasts: string[] = [];
  const app = open("./media.tsx", {
    width: 360,
    platform: "android",
    host: {
      params,
      handlers: {
        "fluxdown.toast": (data: unknown) => {
          const { text } = data as { text: string };
          toasts.push(text);
          return null;
        },
        "fluxdown.invoke": (data: unknown) => {
          const { name, args } = data as { name: string; args: unknown };
          calls.push({ name, args });
          const failure = failures[name];
          if (failure !== undefined) throw new Error(failure);
          if (name === "look") {
            state = { ...state, lookup: { state: "running", url: String(args), title: "", formats: [], message: "" } };
            return null;
          }
          if (name === "convert") {
            state = { ...state, jobs: [{ id: 1, source: "clip.mkv", output: "clip.mp3", state: "running", message: "" }] };
            return null;
          }
          if (name === "download") state = { ...state, downloads: 1 };
          return name === "progress" ? { jobs: state.jobs, lookup: state.lookup, downloads: state.downloads } : state;
        },
      },
    },
  });
  return { app, calls, toasts, failures, update: (next: Partial<State>) => void (state = { ...state, ...next }) };
}

test("解析完成后自动列出格式并下载", async () => {
  const { app: opening, calls, update } = setup({});
  const app = await opening;
  await app.waitFor("No finished audio or video yet");
  await app.type("id:url", "https://example.com/watch");
  await app.press("Look up");
  await app.waitFor("Looking up…");
  update({ lookup: { state: "done", url: "https://example.com/watch", title: "A clip", formats: [{ id: "22", label: "720p · mp4" }], message: "" } });
  await app.waitFor("720p · mp4");
  await app.press("Download");
  expect(calls.some((call) => call.name === "download" && call.args === "22")).toBe(true);
  // 下载结束后，不用重新打开就能转换它。
  update({ downloads: 0, media: [{ taskId: "t1", name: "A clip.mp4" }] });
  await app.waitFor("A clip.mp4");
});

test("转换失败时写出原因，长文件名不把按钮挤出屏幕", async () => {
  const { app: opening, calls, update } = setup({ media: [{ taskId: "t1", name: `${"long-name-".repeat(12)}.mkv` }] });
  const app = await opening;
  await app.waitFor("MP3");
  const button = app.layout("MP4")!;
  expect(button.x + button.width).toBeLessThanOrEqual(360);
  await app.press("MP3");
  await app.waitFor("Converting");
  expect(calls.find((call) => call.name === "convert")?.args).toEqual({ taskId: "t1", target: "mp3" });
  update({ jobs: [{ id: 1, source: "clip.mkv", output: "clip.mp3", state: "failed", message: "No space left on device" }] });
  await app.waitFor("No space left on device");
});

test("断线期间只提示一次，恢复后接着更新", async () => {
  const running = { id: 1, source: "clip.mkv", output: "clip.mp3", state: "running" as const, message: "" };
  const { app: opening, calls, toasts, failures, update } = setup({ jobs: [running] }, { progress: "offline" });
  const app = await opening;
  await app.waitUntil(() => calls.filter((call) => call.name === "progress").length >= 3);
  expect(toasts).toEqual(["offline"]);
  delete failures.progress;
  update({ jobs: [{ ...running, state: "done" }] });
  await app.waitFor("Done");
});

test("解析结果过期时说明并清掉旧列表", async () => {
  const lookup = { state: "done" as const, url: "https://a.example", title: "A clip", formats: [{ id: "22", label: "720p · mp4" }], message: "" };
  const { app: opening, toasts, update } = setup({ lookup }, { download: "expired" });
  const app = await opening;
  await app.waitFor("720p · mp4");
  update({ lookup: null });
  await app.press("Download");
  await app.waitUntil(() => !app.shows("720p · mp4"));
  expect(toasts).toEqual(["This result has expired. Look the link up again."]);
});

test("缺少组件时说明缺哪个", async () => {
  const app = await setup({ ffmpeg: false }).app;
  await app.waitFor("This host has no FFmpeg, so some features are unavailable. See External components in the plugin settings.");
});
