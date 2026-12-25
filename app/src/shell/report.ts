// 页面渲染出错时记进外壳日志。只记错误类型与位置，不记消息：里面可能有链接或文件名。
import { bridge } from "../bridge";

export function reportCrash(where: string, error: unknown): void {
  const kind = error instanceof Error ? error.name : typeof error;
  bridge.native.log.write({ level: "error", message: `${where} crashed: ${kind}` }).catch(() => {
    // 日志本身写不进去，没有别的出口。
  });
  // 开发时要看到完整内容；发布构建里这一段被移除。
  if (process.env.NODE_ENV !== "production") console.error(where, error);
}
