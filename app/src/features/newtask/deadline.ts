// 等主机的时限。连接还在、但主机一直不答复时，核心不会自己放弃，面板会一直等下去。
import { BridgeError } from "../../bridge";
import { transportError } from "../../shared/reducer";
import { session, type TargetOptions, type TargetSession } from "../../store";

/** 同 Web 的请求时限。 */
const LIMIT_MS = 30_000;

function limited<T>(work: Promise<T>, late: () => Error): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(late()), LIMIT_MS);
    work.then(resolve, reject).finally(() => clearTimeout(timer));
  });
}

/** 到时没有答复按「发出去了，不知道结果」拒绝；请求本身撤不回来。 */
export const answered = <T>(request: Promise<T>): Promise<T> =>
  limited(request, () => transportError("no answer in time", "timeout", "receiptLost"));

/** 同 `session.openTarget`，到时还没连上按连接超时拒绝。 */
export async function openInTime(hostId: string, options?: TargetOptions): Promise<TargetSession> {
  const opening = session.openTarget(hostId, options);
  let late = false;
  try {
    return await limited(opening, () => {
      late = true;
      return new BridgeError("timeout", "connection timed out");
    });
  } finally {
    if (late) void opening.then((target) => target.close(), () => {});
  }
}
