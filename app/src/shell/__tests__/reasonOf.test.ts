import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../bridge";
import { restoreError, toRpcError } from "../../bridge/error";
import { t } from "../../i18n";
import { reasonOf } from "../reasonOf";

const NAS = "书房 NAS";
const rejected = (code: string, data?: unknown) => toRpcError(new BridgeError(code, "raw diagnostics", data), "daemon.task.pause");

describe("请求失败的原因", () => {
  test("外壳给的 text 原样显示，不论错误码", () => {
    for (const code of ["notFound", "unavailable", "timeout", "internal"]) {
      expect(reasonOf(new BridgeError(code, "ENOENT", undefined, "「报告.pdf」已被移走"), NAS)).toBe("「报告.pdf」已被移走");
    }
  });

  test("只有原文时按错误码说明，原文不出现", () => {
    const codes = [
      "notFound", "permissionDenied", "unsupported", "ioError", "invalidArgument", "conflict",
      "unavailable", "timeout", "unauthorized", "protocolIncompatible", "internal",
    ];
    const texts = codes.map((code) => reasonOf(new BridgeError(code, "raw diagnostics"), NAS));
    for (const text of texts) expect(text).not.toContain("raw diagnostics");
    // 每个错误码各有一句，没有落到同一句通用说明上。
    expect(new Set(texts).size).toBe(codes.length);
    expect(reasonOf(rejected("invalidArgument"), NAS)).not.toContain("raw diagnostics");
  });

  test("经界面还原后 text 与原文分开保留", () => {
    const sent = (failure: object) => restoreError(new Error(JSON.stringify(failure)));
    expect(sent({ code: "ioError", message: "EIO", text: "存不进去" })).toMatchObject({ code: "ioError", message: "EIO", text: "存不进去" });
    expect(sent({ code: "ioError", message: "EIO" }).text).toBeNull();
  });

  test("断线与超时写出请求发往的主机，并分清有没有发出", () => {
    expect(reasonOf(rejected("unavailable", { dispatchNotDelivered: true }), NAS)).toBe(t("appHostNotSent", { name: NAS }));
    expect(reasonOf(rejected("unavailable"), NAS)).toBe(t("appHostAnswerLost", { name: NAS }));
    expect(reasonOf(rejected("timeout"), NAS)).toBe(t("appHostNoAnswer", { name: NAS }));
  });

  test("主机的拒绝按错误码说明，不写成断线", () => {
    expect(reasonOf(rejected("conflict"), NAS)).toBe(t("localServiceConflict"));
  });
});
