// 配对：发起、在后台继续、收到的请求，以及没有走完的配对。
import { computed, effect, untracked } from "nsh";
import { launch } from "../../bridge";
import { t } from "../../i18n";
import { appVisible, registerCommand, registerSheet, router } from "../../shell";
import { hosts } from "../../store";
import { watchAnswers } from "./answer";
import { resumePairings, retrySaved } from "./flow";
import { RequestSheet, watchRequests } from "./incoming";
import { PairingSheet } from "./PairingSheet";

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerSheet("pairing", PairingSheet);
  registerSheet("pairingRequest", RequestSheet, { hostScoped: true });
  registerCommand({
    id: "pair-device",
    title: () => t("appPairTitle"),
    icon: "link",
    keywords: () => t("appPairAliases").split(","),
    run: () => router.present({ name: "pairing" }),
  });
  // 外部下载确认窗只建任务，不处理配对。
  if (launch.surface === "capture") return;
  watchRequests();
  watchAnswers();
  // 名册每次变化都会通知 `loaded()`；只在启动与回到前台时处理，不随主机增减重跑。
  const ready = computed(() => hosts.loaded() && appVisible());
  let resumed = false;
  effect(() => {
    if (!ready()) return;
    untracked(() => (resumed ? retrySaved() : resumePairings()));
    resumed = true;
  });
}
