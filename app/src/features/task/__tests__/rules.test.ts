import { describe, expect, test } from "nsh/test";
import { HASH_ALGORITHM_LABELS } from "../../../shared/files";
import { HASH_ALGORITHMS } from "../../../shared/protocol";
import { t } from "../../../i18n";
import { amountText, hasProgress } from "../model";
import { joinFileName, splitFileName } from "../names";
import { downloadLimitOf, limitToKib, nextAt, parseHeaders, parseTags } from "../rules";
import { lengthOf, parseExpected } from "../verify";

describe("文件名与扩展名", () => {
  const NAMES: readonly (readonly [name: string, stem: string, extension: string])[] = [
    ["movie.mkv", "movie", "mkv"],
    ["backup.tar.gz", "backup", "tar.gz"],
    ["LICENSE", "LICENSE", ""],
    [".gitignore", ".gitignore", ""],
    ["app v2.13", "app v2.13", ""],
    ["会议纪要.finalversion", "会议纪要.finalversion", ""],
    ["archive.7z", "archive", "7z"],
  ];
  for (const [name, stem, extension] of NAMES) {
    test(name, () => {
      expect(splitFileName(name)).toEqual({ stem, extension });
      expect(joinFileName({ stem, extension })).toBe(name);
    });
  }

  test("多写的点与空白不进文件名", () => {
    expect(joinFileName({ stem: " a ", extension: " .mkv " })).toBe("a.mkv");
    expect(joinFileName({ stem: "  ", extension: "mkv" })).toBe("");
  });
});

const view = {
  state: "paused",
  preparing: false,
  errorMessage: "",
  fileMissing: false,
  duplicateDownload: false,
  downloadedBytes: 0,
  sizeBytes: 0,
  progress: 0.25,
  completedAtSecs: 0,
} as const;

test("什么都没下载就停下的任务没有进度可看；正在取文件信息的有", () => {
  expect(hasProgress({ ...view, state: "failed" }, undefined)).toBe(false);
  expect(hasProgress({ ...view, state: "failed", downloadedBytes: 1 }, undefined)).toBe(true);
  expect(hasProgress({ ...view, state: "pending" }, undefined)).toBe(false);
  expect(hasProgress({ ...view, state: "pending", preparing: true }, undefined)).toBe(true);
  expect(hasProgress({ ...view, sizeBytes: 100 }, undefined)).toBe(true);
  expect(hasProgress({ ...view, state: "completed", sizeBytes: 100 }, undefined)).toBe(false);
});

test("进度条下面写大小；按分片下载时写分片数，还没有数据时什么都不写", () => {
  expect(amountText({ ...view, downloadedBytes: 1024 ** 2, sizeBytes: 4 * 1024 ** 2 }, undefined)).toBe("1.0\u00a0MB / 4.0\u00a0MB");
  expect(amountText({ ...view, downloadedBytes: 1024 ** 2, sizeBytes: 0 }, { hlsFragments: { written: 12, total: 48 } })).toBe(
    `1.0\u00a0MB · ${t("appTaskFragments", { done: 12, total: 48 })}`,
  );
  expect(amountText({ ...view, downloadedBytes: 1024 ** 2, sizeBytes: 0 }, undefined)).toBe(t("appTaskSizeUnknown"));
  expect(amountText({ ...view, downloadedBytes: 0, sizeBytes: 0 }, undefined)).toBe("");
});

describe("请求头", () => {
  test("每行一条，值里可以有冒号", () => {
    expect(parseHeaders("Referer: https://a.example/x\n\nX-Token:1")).toEqual({
      headers: { Referer: "https://a.example/x", "X-Token": "1" },
    });
  });

  test("值可以是中文", () => {
    expect(parseHeaders("Referer: https://a.example/中文")).toEqual({ headers: { Referer: "https://a.example/中文" } });
  });

  const BAD: readonly (readonly [title: string, text: string, badLine: number])[] = [
    ["没有冒号", "Referer: a\nnonsense", 2],
    ["名称重复", "Accept: a\naccept: b", 2],
    ["名称为空", ": a", 1],
    ["值里有控制字符", "X-Name: a\u0007b", 1],
  ];
  for (const [title, text, badLine] of BAD) {
    test(`${title}时指出是哪一行`, () => {
      expect(parseHeaders(text)).toEqual({ badLine });
    });
  }
});

describe("主机支持的每种算法都能从粘贴的内容认出", () => {
  for (const algorithm of HASH_ALGORITHMS) {
    const label = HASH_ALGORITHM_LABELS[algorithm] ?? algorithm;
    const hex = "a".repeat(lengthOf(algorithm));
    const other = algorithm === "md5" ? "sha1" : "md5";
    const written = [hex, `${label}: ${hex}`, `${algorithm}=${hex}`, `${algorithm.toUpperCase()} (a b.iso) = ${hex}`, `${hex}  a b.iso`];
    for (const text of written) {
      test(`${label} ${text.replace(hex, "…")}`, () => {
        expect(parseExpected(text, other)).toEqual({ algorithm, hex, detected: true });
      });
    }
  }
});

test("标签去掉空白与重复", () => {
  expect(parseTags("工作, 影片，工作、\n 归档 ")).toEqual(["工作", "影片", "归档"]);
});

test("不足 1 KiB 的限速不会变成不限", () => {
  expect(limitToKib(1)).toBe(1);
  expect(limitToKib(0)).toBe(0);
  expect(limitToKib(2048)).toBe(2);
});

test("限速取任务实际生效的那一处", () => {
  const properties = { downloadLimitBps: 1024, userAgent: "", authRef: "", category: "", tags: [], scheduledAt: 0 };
  expect(downloadLimitOf({ url: "https://a.example/f", btDownloadLimitBps: 4096, properties })).toBe(1024);
  expect(downloadLimitOf({ url: "magnet:?xt=urn:btih:00", btDownloadLimitBps: 4096, properties })).toBe(4096);
});

test("计划时刻总在将来，当天已过就取明天", () => {
  expect(nextAt(new Date(2026, 11, 31, 15, 20), 23)).toEqual(new Date(2026, 11, 31, 23));
  expect(nextAt(new Date(2026, 11, 31, 23, 0), 23)).toEqual(new Date(2027, 0, 1, 23));
  expect(nextAt(new Date(2026, 11, 31, 0, 30), 7)).toEqual(new Date(2026, 11, 31, 7));
});
