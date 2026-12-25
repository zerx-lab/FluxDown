// 系统唤起（分享、浏览器接管、文件打开）与应用内网页触发的下载：打开新建下载，结束后告诉外壳结果。
// 系统唤起由外壳逐个发来，收到 `capture.done` 才发下一个；网页触发的由调用方决定是否排队。
import { untracked } from "nsh";
import { bridge, type CaptureRequest, type CaptureResult } from "../bridge";
import { logFailure } from "../store/log";
import { currentSheet, leaveSheet, presentSheet } from "./sheets";

const results = new Map<string, CaptureResult>();

/** 新建面板在提交有结果后调用；没有调用就关闭，按放弃处理。 */
export function settleCapture(id: string, result: Exclude<CaptureResult, "dismissed">): void {
  results.set(id, result);
}

export interface CaptureOptions {
  /** 不收起已打开的面板，排在它们后面。缺省时收起正在显示的，立即显示这一个。 */
  wait?: boolean;
  /** 面板退场、`capture.done` 发出之后调用一次。 */
  onClosed?: () => void;
}

/** 打开新建下载处理这个请求，面板关闭后发 `capture.done`。 */
export function openCapture(request: CaptureRequest, options?: CaptureOptions): void {
  const wait = options?.wait === true;
  // 刚从别的应用过来，先看这一个，还在等的排到它后面。原来打开的面板有没保存的内容时先问，
  // 选择继续编辑就等它关闭后再显示这一个。
  if (!wait) leaveSheet(untracked(currentSheet));
  presentSheet(
    { name: "newTask", capture: request },
    () => {
      const result = results.get(request.id) ?? "dismissed";
      results.delete(request.id);
      bridge.native.capture
        .done({ id: request.id, result })
        .catch((error: unknown) => logFailure(bridge, "capture.done", error));
      options?.onClosed?.();
    },
    wait ? "last" : "next",
  );
}
