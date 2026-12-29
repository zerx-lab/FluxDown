// 单条链接提交前查它是不是一批文件：同 Web，超时、失败与空清单都按单个文件建。
import type { CreateTaskRequest, ResolvePreviewResponse } from "../../../shared/protocol";
import type { LinkFiles } from "../../../shell";
import type { SessionRpc } from "../../../store";
import { FilesSheet } from "./FilesSheet";

/** 同 Web 与电脑端的预解析时限。 */
const TIMEOUT_MS = 90_000;

export async function findFiles(rpc: SessionRpc, request: CreateTaskRequest): Promise<LinkFiles | null> {
  const { url, cookies, referrer, userAgent, headers } = request;
  // NSH 的类型库没有 `Promise.withResolvers`。
  const preview = await new Promise<ResolvePreviewResponse | null>((resolve) => {
    const timer = setTimeout(() => resolve(null), TIMEOUT_MS);
    rpc.daemon.group
      .resolvePreview({
        url,
        cookies: cookies || undefined,
        referrer: referrer || undefined,
        userAgent: userAgent || undefined,
        extraHeaders: headers ?? undefined,
      })
      .then(resolve, () => resolve(null))
      .finally(() => clearTimeout(timer));
  });
  if (preview === null || preview.error !== "" || preview.items.length === 0) return null;
  return { picker: (props) => <FilesSheet {...props} preview={preview} sourceUrl={url} /> };
}
