// 页面脚本只认本机主机：装在别的主机上的插件不在这台手机的浏览器里运行。
import { LOCAL_HOST_ID } from "../../../bridge";
import { session, type SessionRpc } from "../../../store";

/** 用本机主机做一件事；当前主机是别的时临时开一条会话。 */
export async function onLocal<T>(run: (rpc: SessionRpc) => Promise<T>): Promise<T> {
  const target = await session.openTarget(LOCAL_HOST_ID);
  try {
    return await run(target.rpc);
  } finally {
    void target.close();
  }
}
