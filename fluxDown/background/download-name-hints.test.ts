import { describe, expect, test } from "bun:test";
import { DownloadNameHintCapture } from "./download-name-hints";

const PAGE = "https://agency.test/notices?year=2026";
const HREF = "https://agency.test/get?id=december";
const FILE = "https://cdn.test/files/official.pdf";
const HINTS = { linkText: "December notice", pageTitle: "Announcements" };

function fixture() {
  let now = 20_000;
  const capture = new DownloadNameHintCapture(() => now);
  return {
    capture,
    click: () => capture.rememberClick(1, HREF, `${PAGE}#latest`, "  December\nnotice ", HINTS.pageTitle),
    navigate: () => capture.beginNavigation("source", 1, HREF, PAGE, undefined, "https://agency.test"),
    startTime: (offset = 0) => new Date(now + offset).toISOString(),
    advance: (ms: number) => { now += ms; },
  };
}

describe("browser download naming hints", () => {
  test("matches an exact original URL through a redirect, consumes the hints once", () => {
    const { capture, click, navigate, startTime } = fixture();
    click();
    navigate();
    capture.observeRedirect("source");
    capture.beginNavigation("source", 1, FILE, PAGE, undefined, "https://agency.test");
    capture.observeDownloadResponse("source", 1, FILE);

    expect(capture.takeDownload(FILE, FILE, PAGE, startTime())).toBeUndefined();
    expect(capture.takeDownload(HREF, FILE, undefined, startTime())).toBeUndefined();
    expect(capture.takeDownload(HREF, FILE, "https://agency.test/previous-year", startTime())).toBeUndefined();
    expect(capture.takeDownload(HREF, FILE, "https://different.test/notices?year=2026", startTime())).toBeUndefined();
    expect(capture.takeDownload(HREF, FILE, PAGE, startTime(-1))).toBeUndefined();
    expect(capture.takeDownload(HREF, FILE, PAGE, startTime())).toEqual(HINTS);
    expect(capture.takeDownload(HREF, FILE, PAGE, startTime())).toBeUndefined();
  });

  test("does not associate a different tab, href, source page, or request", () => {
    const { capture, click, navigate } = fixture();
    click();
    capture.beginNavigation("wrong-tab", 2, HREF, PAGE, undefined, "https://agency.test");
    expect(capture.takeNavigation("wrong-tab", 2)).toBeUndefined();
    capture.beginNavigation("wrong-href", 1, `${HREF}&different=1`, PAGE, undefined, "https://agency.test");
    expect(capture.takeNavigation("wrong-href", 1)).toBeUndefined();
    navigate();
    expect(capture.takeNavigation("source", 1)).toBeUndefined();
    click();
    capture.beginNavigation("wrong-page", 1, HREF, "https://agency.test/previous-year", undefined, "https://agency.test");
    expect(capture.takeNavigation("wrong-page", 1)).toBeUndefined();
    click();
    capture.beginNavigation("firefox", 1, HREF, undefined, PAGE, undefined);
    expect(capture.takeNavigation("firefox", 2)).toBeUndefined();
    expect(capture.takeNavigation("another-request", 1)).toBeUndefined();
    expect(capture.takeNavigation("firefox", 1)).toEqual(HINTS);
  });

  test("does not claim a click at a redirected hop of an unrelated request", () => {
    const { capture, click, navigate } = fixture();
    capture.beginNavigation("unrelated", 1, "https://agency.test/other", PAGE, PAGE, undefined);
    capture.observeRedirect("unrelated");
    click();
    capture.beginNavigation("unrelated", 1, HREF, PAGE, PAGE, undefined);
    expect(capture.takeNavigation("unrelated", 1)).toBeUndefined();
    navigate();
    expect(capture.takeNavigation("source", 1)).toEqual(HINTS);
  });

  test("discards ambiguous responses to the same URL even if only one tab clicked the link", () => {
    for (const order of [["source", "unrelated"], ["unrelated", "source"]]) {
      const { capture, click, navigate, startTime } = fixture();
      click();
      navigate();
      for (const id of order) {
        capture.observeDownloadResponse(id, id === "source" ? 1 : 2, FILE);
      }
      expect(capture.takeDownload(HREF, FILE, PAGE, startTime())).toBeUndefined();
    }
  });

  test("discards expired clicks and delayed browser responses", () => {
    const { capture, click, navigate, advance, startTime } = fixture();
    click();
    advance(10_000);
    navigate();
    expect(capture.takeNavigation("source", 1)).toBeUndefined();
    click();
    navigate();
    capture.observeDownloadResponse("source", 1, FILE);
    const started = startTime();
    advance(5_000);
    expect(capture.takeDownload(HREF, FILE, PAGE, started)).toBeUndefined();
    advance(5_000);
    expect(capture.takeNavigation("source", 1)).toBeUndefined();
  });

  test("omits blank suggestions and bounds titles without splitting Unicode pairs", () => {
    const { capture, click, navigate } = fixture();
    click();
    capture.rememberClick(1, HREF, PAGE, "\n\x00   ", undefined);
    navigate();
    expect(capture.takeNavigation("source", 1)).toBeUndefined();
    capture.rememberClick(1, HREF, PAGE, undefined, `${"文".repeat(255)}📄more`);
    navigate();
    expect(capture.takeNavigation("source", 1)).toEqual({ pageTitle: "文".repeat(255) });
  });
});
