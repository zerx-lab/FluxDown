// 服务与维护测试的公共部分：带 API 服务能力的假主机。
import { createFakeHost, type FakeHost } from "../../../../bridge/fake/host";
import type { GatewayPatchParams, GatewayStatusDto } from "../../../../shared/protocol";
import { openFixture, type ScreenOptions } from "../../../../shell/__tests__/harness";
import { setConfig, setPreferences } from "../../host/__tests__/harness";

export const OLD_KEY = "OldAccessKey123";

export interface ServiceOptions {
  page: "webhooks" | "api" | "maintenance";
  hostId?: string;
  config?: Record<string, string>;
  gateway?: Partial<GatewayStatusDto>;
  before?: (fake: FakeHost) => void;
  screen?: ScreenOptions;
}

export async function openService({ page, hostId = "nas", config, gateway, before, screen }: ServiceOptions) {
  const fake = createFakeHost({ currentId: hostId });
  const core = fake.core(hostId);
  core.hello.capabilities.push("agent.gateway");
  let key = OLD_KEY;
  const announce = (patch: Partial<GatewayStatusDto>): GatewayStatusDto => {
    const data = { ...core.snapshot.gateway, ...patch };
    core.push({ type: "gatewayChanged", data });
    return data;
  };
  announce({ userTokenConfigured: true, ...gateway });
  core.respond("agent.gateway.revealToken", () => ({ userToken: key }));
  core.respond("agent.gateway.patch", (params) => {
    const { userToken, regenerateUserToken: _, ...rest } = params as GatewayPatchParams;
    if (userToken !== undefined) key = userToken;
    return announce(rest);
  });
  core.respond("agent.preferences.patch", (params) => ({
    ok: true,
    revision: setPreferences(fake, hostId, (params as { values: Record<string, string> }).values),
  }));
  if (config) setConfig(fake, hostId, config);
  before?.(fake);
  const shell = await openFixture(fake, "./fixtures/services.tsx", { height: 4000, ...screen });
  await shell.app.press(`打开 ${page}`);
  return { ...shell, core, key: () => key, config: () => core.snapshot.daemon.config.values };
}
