// 单个域的界面测试：测试用界面装进真实壳层，外壳换成内存样例。
import type { LaunchParams } from "../../../bridge";
import type { FakeCore } from "../../../bridge/fake/core";
import { createFakeHost, type FakeHost } from "../../../bridge/fake/host";
import { openFixture, openUnqueued, type ScreenOptions, type Shell } from "../../../shell/__tests__/harness";

export interface Screen extends Shell {
  core: FakeCore;
}

export interface StartOptions extends ScreenOptions {
  /** 启动时的当前主机，默认本机；`core` 与 `before` 都是它的。 */
  currentId?: string;
  params?: Partial<LaunchParams>;
  /** 确认框开着时也收推送，见 `openUnqueued`。 */
  pushWhileAsking?: boolean;
}

export async function openScreen(
  entry: string,
  before?: (core: FakeCore, fake: FakeHost) => void,
  { currentId, params, pushWhileAsking, ...open }: StartOptions = {},
): Promise<Screen> {
  const fake = createFakeHost({ currentId, params });
  const core = fake.core(currentId);
  before?.(core, fake);
  return { ...(await (pushWhileAsking ? openUnqueued : openFixture)(fake, entry, open)), core };
}
