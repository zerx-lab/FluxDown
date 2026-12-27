// 根页标题下的当前主机；全应用唯一的切换入口（DESIGN §3.3）。
import type { JSX } from "nsh";
import { t } from "../i18n";
import { type HostUpdateStage, hosts, hostUpdate, session } from "../store";
import { HostPill, type StatusTone } from "../ui";
import { router } from "./router";

/** 放进下载、订阅、设置三个根页的 `Page tag`。 */
export function HostTag(): JSX.Element {
  const state = () => connection();
  return (
    <HostPill
      name={hosts.name(session.hostId())}
      status={state().tone}
      detail={state().detail}
      onPress={() => router.present({ name: "hosts" })}
      accessibilityHint={t("mobileHostSwitchTitle")}
    />
  );
}

const UPDATING: ReadonlySet<HostUpdateStage> = new Set(["downloading", "installing", "restarting"]);

function connection(): { tone: StatusTone; detail?: string } {
  const target = session.switching();
  if (target !== null) return { tone: "busy", detail: t("mobileHostSwitching", { name: hosts.name(target) }) };
  // 主机重启期间会反复重开会话，先看更新的进展，再看会话。
  const update = hostUpdate.of(session.hostId());
  if (update !== null) {
    return UPDATING.has(update.stage)
      ? { tone: "busy", detail: t("appHostUpdatingShort") }
      : { tone: "warning", detail: t("appHostVersionShort") };
  }
  switch (session.phase()) {
    case "connecting":
      return { tone: "busy", detail: t("mobileHostConnConnecting") };
    case "stale":
      return { tone: "busy", detail: t("mobileHostConnStale") };
    case "failed":
      return { tone: "warning", detail: t("mobileHostConnFailed") };
    case "syncing":
    case "ready":
      return { tone: "success" };
  }
}
