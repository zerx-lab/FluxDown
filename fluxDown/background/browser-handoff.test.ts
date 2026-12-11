import { describe, expect, test } from "bun:test";
import {
  BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE,
  basenameFromBrowserPath,
  isBrowserDownloadReadyToStart,
  isBrowserOnlyScheme,
  isSkippedBrowserHandoffItem,
  shouldNotifyFallbackOnArchiveFailure,
} from "@/utils/download-source";
import {
  carryAcrossRedirect,
  lookupRequestRecord,
  recordCapturedRequest,
  type RequestRecordCache,
} from "./request-record";

describe("browser-handoff helpers", () => {
  test("isBrowserOnlyScheme matches blob: and data: case-insensitively", () => {
    expect(isBrowserOnlyScheme("blob:https://app.example/uuid-1")).toBe(true);
    expect(isBrowserOnlyScheme("DATA:application/pdf;base64,JVBERi0=")).toBe(true);
    expect(isBrowserOnlyScheme("  blob:null/abc  ")).toBe(true);
    expect(isBrowserOnlyScheme("https://example.com/file.pdf")).toBe(false);
    expect(isBrowserOnlyScheme("http://example.com/file.pdf")).toBe(false);
    expect(isBrowserOnlyScheme("magnet:?xt=urn:btih:123")).toBe(false);
  });

  test("302/303 redirect after POST does not carry POST to final GET download URL", () => {
    const cache: RequestRecordCache = new Map();
    const postUrl = "https://service.example/submit";
    const getUrl = "https://cdn.example/files/report.pdf";
    recordCapturedRequest(cache, postUrl, "POST", undefined, 1000);
    carryAcrossRedirect(cache, postUrl, getUrl, 302, 1001);
    carryAcrossRedirect(cache, postUrl, getUrl, 303, 1002);

    expect(lookupRequestRecord(cache, postUrl).method).toBe("POST");
    expect(lookupRequestRecord(cache, getUrl).method).toBeUndefined();
  });

  test("307/308 redirect preserves POST method on final URL", () => {
    const cache: RequestRecordCache = new Map();
    const postUrl = "https://service.example/submit";
    const redirectUrl = "https://service.example/v2/submit";
    recordCapturedRequest(cache, postUrl, "POST", undefined, 1000);
    carryAcrossRedirect(cache, postUrl, redirectUrl, 307, 1001);

    expect(lookupRequestRecord(cache, redirectUrl).method).toBe("POST");
  });

  test("isBrowserDownloadReadyToStart defers while Chrome Save As dialog is open", () => {
    // Chrome Ask-where-to-save: in_progress, filename empty, 0 bytes written
    expect(
      isBrowserDownloadReadyToStart({
        state: "in_progress",
        filename: "",
        bytesReceived: 0,
      }),
    ).toBe(false);

    // Canceled at Save As dialog
    expect(
      isBrowserDownloadReadyToStart({
        state: "interrupted",
        filename: "",
        bytesReceived: 0,
      }),
    ).toBe(false);

    // Confirmed on Chrome or onCreated on Firefox (filename populated)
    expect(
      isBrowserDownloadReadyToStart({
        state: "in_progress",
        filename: "/Users/zero/Downloads/blob-test-1mb.bin",
        bytesReceived: 0,
      }),
    ).toBe(true);

    // Tiny blob/data already finished before first search
    expect(
      isBrowserDownloadReadyToStart({
        state: "complete",
        filename: "",
        bytesReceived: 0,
      }),
    ).toBe(true);

    // Chrome buffers blob/network bytes in background while Save As is still open:
    // bytesReceived > 0 with empty filename MUST still defer!
    expect(
      isBrowserDownloadReadyToStart({
        state: "in_progress",
        filename: "",
        bytesReceived: 1024 * 1024,
      }),
    ).toBe(false);
  });

  test("basenameFromBrowserPath handles Unix and Windows paths", () => {
    expect(basenameFromBrowserPath("/Users/zero/Downloads/B3.pdf")).toBe("B3.pdf");
    expect(basenameFromBrowserPath("C:\\Users\\zero\\Downloads\\report.zip")).toBe("report.zip");
    expect(basenameFromBrowserPath("  ")).toBe("");
  });

  test("isSkippedBrowserHandoffItem rejects history, interrupted, and vanished files", () => {
    const now = Date.parse("2026-12-10T18:52:52.000Z");
    const ago = (seconds: number) => new Date(now - seconds * 1000).toISOString();

    // Historical completed blob/data record replayed on browser startup
    expect(
      isSkippedBrowserHandoffItem(
        { state: "complete", startTime: ago(86_400), endTime: ago(86_000), exists: true },
        now,
      ),
    ).toBe(true);

    // Completed item whose file was moved or deleted, even with recent or missing timestamps
    expect(
      isSkippedBrowserHandoffItem(
        { state: "complete", startTime: ago(5), endTime: ago(1), exists: false },
        now,
      ),
    ).toBe(true);
    expect(
      isSkippedBrowserHandoffItem({ state: "complete", exists: false }, now),
    ).toBe(true);

    // Interrupted download
    expect(
      isSkippedBrowserHandoffItem({ state: "interrupted", startTime: ago(1) }, now),
    ).toBe(true);

    // Active or freshly completed download still on disk must proceed
    expect(
      isSkippedBrowserHandoffItem({ state: "in_progress", startTime: ago(1), exists: true }, now),
    ).toBe(false);
    expect(
      isSkippedBrowserHandoffItem(
        { state: "complete", startTime: ago(2), endTime: ago(1), exists: true },
        now,
      ),
    ).toBe(false);
    expect(
      isSkippedBrowserHandoffItem({ state: "complete", startTime: ago(1) }, now),
    ).toBe(false);
  });

  test("shouldNotifyFallbackOnArchiveFailure suppresses fallback toast when source file is gone", () => {
    expect(
      shouldNotifyFallbackOnArchiveFailure(BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE, true),
    ).toBe(false);
    expect(
      shouldNotifyFallbackOnArchiveFailure(`  ${BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE}\n`, undefined),
    ).toBe(false);
    expect(
      shouldNotifyFallbackOnArchiveFailure("move browser download file: permission denied", false),
    ).toBe(false);
    expect(
      shouldNotifyFallbackOnArchiveFailure("move browser download file: permission denied", true),
    ).toBe(true);
    expect(
      shouldNotifyFallbackOnArchiveFailure("rpc timeout", undefined),
    ).toBe(true);
  });
});
