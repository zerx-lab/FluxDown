import { describe, expect, test } from "bun:test";
import { BrowserDownloadSourceCapture } from "./browser-download-source";

const PAGE = "https://source.test/releases?version=2";
const FIRST = "https://source.test/get?id=2";
const HOP = "https://mirror.test/sign?id=abc";
const FINAL = "https://cdn.test/files/release.zip";
const event = (url: string, requestId = "download", tabId = 1) => ({ requestId, tabId, url });
const chrome = { type: "main_frame", frameId: 0, initiator: "https://source.test" };

function fixture() {
  let now = 20_000;
  return {
    capture: new BrowserDownloadSourceCapture(() => now),
    start: (offset = 0) => new Date(now + offset).toISOString(),
    advance: (ms: number) => { now += ms; },
  };
}

describe("browser download provenance", () => {
  test("Chromium joins the clicked page and first hop to one download without a Referer", () => {
    const { capture, start } = fixture();
    capture.rememberClick(1, `${FIRST}#link`, `${PAGE}#active`);
    capture.beginRequest({ ...event(FIRST), ...chrome }, PAGE);
    capture.observeRedirect(event(FIRST), HOP);
    capture.beginRequest({ ...event(HOP), ...chrome }, "https://source.test/other");
    capture.observeRedirect(event(HOP), FINAL);
    capture.beginRequest({ ...event(FINAL), ...chrome }, "https://source.test/other");
    capture.observeResponse(event(FINAL));

    expect(capture.takeDownload(HOP, FINAL, undefined, start())).toBeUndefined();
    expect(capture.takeDownload(FIRST, FINAL, undefined, start(-1))).toBeUndefined();
    expect(capture.takeDownload(FIRST, FINAL, undefined, start())).toEqual({ pageUrl: PAGE, firstUrl: FIRST });
    expect(capture.takeDownload(FIRST, FINAL, undefined, start())).toBeUndefined();
  });

  test("Firefox blocking uses the initiating frame and the exact redirect request id", () => {
    const { capture } = fixture();
    const frame = { type: "sub_frame", frameId: 3, originUrl: `${PAGE}#active`, documentUrl: "https://embedder.test/" };
    capture.beginRequest({ ...event(FIRST), ...frame });
    capture.observeRedirect(event(FIRST), FINAL);

    expect(capture.takeNavigation(event(FINAL, "unrelated"))).toBeUndefined();
    expect(capture.takeNavigation(event(FINAL, "download", 2))).toBeUndefined();
    expect(capture.takeNavigation(event(HOP))).toBeUndefined();
    expect(capture.takeNavigation(event(FINAL))).toEqual({ pageUrl: PAGE, firstUrl: FIRST });
  });

  test("a tab origin alone cannot verify the Referer path, and an unrelated click cannot supply it", () => {
    const { capture, start } = fixture();
    capture.rememberClick(1, "https://cdn.test/unrelated.zip", PAGE);
    capture.beginRequest({ ...event(FINAL), ...chrome }, PAGE);
    capture.observeResponse(event(FINAL));
    expect(capture.takeDownload(FINAL, FINAL, "https://source.test/different-path", start())).toBeUndefined();
  });

  test("a direct Chromium download can verify its Referer against the source tab at request start", () => {
    const { capture, start } = fixture();
    capture.beginRequest({ ...event(FINAL), ...chrome, type: "other" }, `${PAGE}#view`);
    capture.observeResponse(event(FINAL));
    expect(capture.takeDownload(FINAL, FINAL, PAGE, start())).toEqual({ pageUrl: PAGE });
  });

  test("multiple response identities for a target and a missing first request are not inferred", () => {
    const { capture, start } = fixture();
    capture.beginRequest({ ...event(FIRST), ...chrome }, PAGE);
    capture.observeRedirect(event(FIRST), FINAL);
    capture.observeResponse(event(FINAL));
    capture.observeResponse(event(FINAL, "unrelated", 2));
    expect(capture.takeDownload(FIRST, FINAL, PAGE, start())).toBeUndefined();

    capture.observeRedirect(event(HOP, "orphan"), FINAL);
    capture.beginRequest({ ...event(FINAL, "orphan"), ...chrome, originUrl: PAGE });
    expect(capture.takeNavigation(event(FINAL, "orphan"))).toBeUndefined();
  });

  test("invalid or oversized source URLs stay omitted independently", () => {
    const { capture } = fixture();
    const authenticated = "https://user:password@source.test/download";
    capture.beginRequest({ ...event(authenticated), ...chrome, originUrl: PAGE });
    capture.observeRedirect(event(authenticated), FINAL);
    expect(capture.takeNavigation(event(FINAL))).toEqual({ pageUrl: PAGE });

    capture.beginRequest({ ...event(`${FIRST}#tab`, "bound"), ...chrome, originUrl: `https://source.test/${"文".repeat(1_000)}` });
    capture.observeRedirect(event(FIRST, "bound"), FINAL);
    expect(capture.takeNavigation(event(FINAL, "bound"))).toEqual({ firstUrl: FIRST });

    capture.beginRequest({ ...event(FINAL, "private"), ...chrome, originUrl: authenticated });
    expect(capture.takeNavigation(event(FINAL, "private"))).toBeUndefined();

    capture.beginRequest({ ...event(FINAL, "parent-only"), type: "sub_frame", frameId: 4, documentUrl: PAGE });
    expect(capture.takeNavigation(event(FINAL, "parent-only"))).toBeUndefined();
  });

  test("a later DownloadItem cannot reuse a stale response", () => {
    const { capture, advance, start } = fixture();
    capture.beginRequest({ ...event(FINAL), ...chrome, originUrl: PAGE });
    capture.observeResponse(event(FINAL));
    advance(2_000);
    expect(capture.takeDownload(FINAL, FINAL, PAGE, start())).toBeUndefined();
    expect(capture.takeDownload(FINAL, FINAL, PAGE, start(-2_000))).toEqual({ pageUrl: PAGE });
  });
});
