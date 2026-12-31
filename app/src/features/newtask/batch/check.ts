// 核对哪些链接已经在主机的任务表里。中断、停下或没有等到回执时，链接可能已经建好，放回表单之前先排除它们。
import { METHOD, type TaskDto } from "../../../shared/protocol";
import { RpcError } from "../../../shared/reducer";
import type { SessionRpc } from "../../../store";
import { withoutPasswords } from "../options/model";
import type { BatchLink } from "./types";

/** 普通任务每页约 1.6 MB。 */
const PAGE = 2000;

/** 从 `cursor` 之后取一页。行太宽、一页装不进单帧时主机拒绝整页，减半重试，直到单行；`limit` 是实际用的行数。 */
async function pageAfter(rpc: SessionRpc, cursor: string | undefined, limit: number): Promise<{ tasks: TaskDto[]; limit: number }> {
  try {
    return { tasks: await rpc.call<TaskDto[]>(METHOD.DAEMON_TASK_LIST, { limit, cursor }), limit };
  } catch (error) {
    if (limit <= 1 || !(error instanceof RpcError) || !error.is("invalidArgument")) throw error;
    return pageAfter(rpc, cursor, Math.floor(limit / 2));
  }
}

/**
 * `links` 里主机还没有任务的那些；连不上时拒绝。本机记录里没有密码，两边都按去掉密码的写法比较。
 * 主机可能把 `url` 换成解析出的地址，提交时的那个在 `originUrl`。
 */
export async function notListed(rpc: SessionRpc, links: readonly BatchLink[]): Promise<BatchLink[]> {
  const missing = new Set(links.map(({ key }) => withoutPasswords(key)));
  let cursor: string | undefined;
  let limit = PAGE;
  do {
    const page = await pageAfter(rpc, cursor, limit);
    const { tasks } = page;
    limit = page.limit;
    for (const { url, originUrl } of tasks) {
      missing.delete(withoutPasswords(url));
      // 主机的原始回执省略空字段。
      if (originUrl) missing.delete(withoutPasswords(originUrl));
    }
    cursor = tasks.length < limit ? undefined : tasks.at(-1)?.taskId;
  } while (cursor !== undefined && missing.size > 0);
  return links.filter(({ key }) => missing.has(withoutPasswords(key)));
}
