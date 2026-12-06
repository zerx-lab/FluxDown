import { describe, expect, test } from "bun:test";
import { captureStatusKey, nextCaptureActions, PENDING_MAX_AGE_MS, reconcilePending, remoteCaptureConfig } from "./capture-logic";
import type { CaptureSettings, PendingCapture } from "./capture-logic";

const NOW = 1_000_000_000_000;
const DAY = 24 * 60 * 60 * 1000;

const settings: CaptureSettings = {
  fallbackOnReject: true,
  fallbackOnCancel: false,
  askExcludeAfterCancels: true,
};

function capture(id: string, overrides: Partial<PendingCapture> = {}): PendingCapture {
  return { id, url: `https://example.com/${id}.zip`, host: "example.com", createdAt: NOW - 1000, requiresReplay: false, ...overrides };
}

describe("nextCaptureActions", () => {
  test("rejected + fallbackOnCancel：记录被拒并回退", () => {
    const c = capture("a");
    const { actions, keep } = nextCaptureActions([c], { a: "rejected" }, { ...settings, fallbackOnCancel: true }, {}, NOW);
    expect(actions).toEqual([
      { kind: "recordReject", host: "example.com" },
      { kind: "fallback", capture: c },
    ]);
    expect(keep).toEqual([]);
  });

  test("rejected 且 fallbackOnCancel 关闭：只记录，不回退", () => {
    const { actions } = nextCaptureActions([capture("a")], { a: "rejected" }, settings, {}, NOW);
    expect(actions).toEqual([{ kind: "recordReject", host: "example.com" }]);
  });

  test("第 3 次被拒触发询问；前两次不触发", () => {
    const stats = { "example.com": [NOW - 2 * DAY, NOW - DAY] };
    const third = nextCaptureActions([capture("a")], { a: "rejected" }, settings, stats, NOW);
    expect(third.actions).toContainEqual({ kind: "askExclude", host: "example.com" });

    const second = nextCaptureActions([capture("a")], { a: "rejected" }, settings, { "example.com": [NOW - DAY] }, NOW);
    expect(second.actions.some((a) => a.kind === "askExclude")).toBe(false);
  });

  test("7 天前的被拒不计数；已有站点配置或关闭询问时不询问", () => {
    const old = { "example.com": [NOW - 8 * DAY, NOW - 9 * DAY] };
    expect(
      nextCaptureActions([capture("a")], { a: "rejected" }, settings, old, NOW).actions.some((a) => a.kind === "askExclude"),
    ).toBe(false);

    const recent = { "example.com": [NOW - DAY, NOW - 2 * DAY] };
    expect(
      nextCaptureActions([capture("a")], { a: "rejected" }, settings, recent, NOW, new Set(["example.com"])).actions.some(
        (a) => a.kind === "askExclude",
      ),
    ).toBe(false);
    expect(
      nextCaptureActions([capture("a")], { a: "rejected" }, { ...settings, askExcludeAfterCancels: false }, recent, NOW).actions.some(
        (a) => a.kind === "askExclude",
      ),
    ).toBe(false);
  });

  test("failed 按 fallbackOnReject 回退；accepted 直接移除", () => {
    const f = capture("f");
    expect(nextCaptureActions([f], { f: "failed" }, settings, {}, NOW).actions).toEqual([{ kind: "fallback", capture: f }]);
    expect(nextCaptureActions([f], { f: "failed" }, { ...settings, fallbackOnReject: false }, {}, NOW).actions).toEqual([]);
    const done = nextCaptureActions([capture("a")], { a: "accepted" }, settings, {}, NOW);
    expect(done.actions).toEqual([]);
    expect(done.keep).toEqual([]);
  });

  test("delayed cancellation or failure of a POST never starts a browser GET", () => {
    const cancelled = capture("cancelled", { requiresReplay: true });
    const failed = capture("failed", { requiresReplay: true });
    const { actions, keep } = nextCaptureActions([cancelled, failed], { cancelled: "rejected", failed: "failed" },
      { ...settings, fallbackOnCancel: true }, {}, NOW);
    expect(actions).toEqual([
      { kind: "recordReject", host: cancelled.host },
      { kind: "notifyCannotReplay", url: cancelled.url },
      { kind: "notifyCannotReplay", url: failed.url },
    ]);
    expect(keep).toEqual([]);
  });

  test("a legacy receipt without the original method cannot safely fall back", () => {
    const legacy = capture("legacy", { requiresReplay: undefined });
    expect(nextCaptureActions([legacy], { legacy: "failed" }, settings, {}, NOW).actions)
      .toEqual([{ kind: "notifyCannotReplay", url: legacy.url }]);
  });

  test.each(["uncertain", "unknown"] as const)("%s delivery warns once without replay or rejection statistics", (state) => {
    const c = capture("receipt");
    const outcome = nextCaptureActions([c], { receipt: state },
      { ...settings, fallbackOnCancel: true, fallbackOnReject: true }, {}, NOW);
    expect(outcome.actions).toEqual([{ kind: "notifyUncertain" }]);
    expect(outcome.keep).toEqual([]);
    expect(nextCaptureActions(outcome.keep, { receipt: state }, settings, {}, NOW).actions).toEqual([]);
  });

  test("manual captures warn about an unknown receipt but never fall back", () => {
    const captures = ["failed", "rejected", "unknown"].map((id) => capture(id, { notifyOnly: true }));
    const outcome = nextCaptureActions(captures,
      { failed: "failed", rejected: "rejected", unknown: "unknown" },
      { ...settings, fallbackOnCancel: true, fallbackOnReject: true }, {}, NOW);
    expect(outcome.actions).toEqual([{ kind: "notifyUncertain" }]);
    expect(outcome.keep).toEqual([]);
  });

  test("pending 与无状态保留；超时丢弃", () => {
    const p = capture("p");
    const stale = capture("s", { createdAt: NOW - PENDING_MAX_AGE_MS - 1 });
    const { actions, keep } = nextCaptureActions([p, stale], { p: "pending", s: "pending" }, settings, {}, NOW);
    expect(actions).toEqual([]);
    expect(keep).toEqual([p]);
    expect(nextCaptureActions([p], {}, settings, {}, NOW).keep).toEqual([p]);
  });
});

describe("reconcilePending", () => {
  test("轮询往返期间新登记的事务不被快照结果覆盖", () => {
    const a = capture("a");
    const b = capture("b"); // 在 captureStatus 的 await 期间由 trackCaptures 追加
    const snapshotIds = new Set(["a"]);
    const { keep } = nextCaptureActions([a], { a: "pending" }, settings, {}, NOW);
    // 修复前：`pending = keep` 会把 b 丢掉。
    expect(reconcilePending([a, b], snapshotIds, keep)).toEqual([a, b]);
  });

  test("快照内已终结的事务被移除，新事务保留", () => {
    const a = capture("a");
    const b = capture("b");
    const { keep } = nextCaptureActions([a], { a: "accepted" }, settings, {}, NOW);
    expect(reconcilePending([a, b], new Set(["a"]), keep)).toEqual([b]);
  });
});

test("HTTP receipts only use credentials for the original server", () => {
  const primary = { remoteUrl: "https://primary.example", remoteToken: "primary-key" };
  const manual = { id: "nas", name: "NAS", remoteUrl: "https://nas.example", remoteToken: "nas-key" };
  const receipt = { remoteUrl: manual.remoteUrl, manualServerId: manual.id };
  expect(remoteCaptureConfig(receipt, primary, [manual])).toEqual({
    remoteUrl: manual.remoteUrl, remoteToken: manual.remoteToken, rejectRedirects: true,
  });
  expect(remoteCaptureConfig(receipt, primary, [{ ...manual, remoteUrl: primary.remoteUrl }])).toBeUndefined();
  expect(remoteCaptureConfig(receipt, { ...primary, remoteUrl: manual.remoteUrl }, [])).toBeUndefined();
  expect(remoteCaptureConfig({ remoteUrl: primary.remoteUrl }, manual, [manual])).toBeUndefined();
});

test("one server's receipt cannot cause replay of another server's download", () => {
  const local = capture("same");
  const remote = capture("same", { url: "https://example.com/other.zip", remote: { remoteUrl: "https://nas.example" } });
  const status = { same: "pending", [captureStatusKey(remote.id, remote.remote)]: "failed" } as const;
  const result = nextCaptureActions([local, remote], status, settings, {}, NOW);
  expect(result.actions).toEqual([{ kind: "fallback", capture: remote }]);
  expect(result.keep).toEqual([local]);
});
