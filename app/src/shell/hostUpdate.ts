// 更新主机与更新应用的动作，根页横幅与主机页共用。
import { launch } from "../bridge";
import { t } from "../i18n";
import { type HostUpdateState, hosts, hostUpdate } from "../store";
import type { ButtonAction } from "../ui";
import { confirm } from "./confirm";
import { settingsPage } from "./registry";
import { router } from "./router";
import { UPDATE_PAGE } from "./routes";

/** `X.Y.Z` 或 `X.Y.Z-rc.N`；预览版早于同号的稳定版。 */
function parts(version: string): number[] {
  const [core = "", preview] = version.split("-");
  const numbers = core.split(".").map(Number);
  return [numbers[0] ?? 0, numbers[1] ?? 0, numbers[2] ?? 0, preview === undefined ? Infinity : Number(/\d+/.exec(preview)?.[0] ?? 0)];
}

function isNewer(version: string, than: string): boolean {
  const other = parts(than);
  for (const [index, value] of parts(version).entries()) {
    const against = other[index] ?? 0;
    if (value !== against) return value > against;
  }
  return false;
}

/** 写明是哪台主机、从哪个版本到哪个版本、会发生什么；取消时为 false。`to` 未知时传空串。 */
export async function confirmHostUpdate(hostId: string, from: string | null, to: string): Promise<boolean> {
  const lines = [t("appHostUpdateConfirmMessage")];
  if (from !== null && to !== "") lines.unshift(t("appHostUpdateFromTo", { from, to }));
  // 应用要求协议版本一致，主机比应用新时可能连不上。
  if (to !== "" && isNewer(to, launch.appVersion)) lines.push(t("appHostUpdateNewer", { version: to }));
  const choice = await confirm({
    title: t("appHostUpdateConfirm", { name: hosts.name(hostId) }),
    message: lines.join("\n"),
    actions: [{ id: "update", label: t("appHostUpdate") }],
  });
  return choice !== null;
}

/** 更新协议版本不同、打不开会话的主机。 */
export async function updateMismatchedHost(hostId: string, { hostVersion, status }: HostUpdateState): Promise<void> {
  if (await confirmHostUpdate(hostId, hostVersion, status?.hasUpdate ? status.latestVersion : "")) await hostUpdate.start(hostId);
}

/** 去应用更新页；没有登记更新页的版本不给这个动作。 */
export function updateAppActions(): ButtonAction[] {
  if (settingsPage(UPDATE_PAGE) === undefined) return [];
  return [
    { label: t("appUpdateApp"), icon: "download", onPress: () => router.open({ name: "settings", page: UPDATE_PAGE }, "settings") },
  ];
}
