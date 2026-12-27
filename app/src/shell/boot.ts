// 壳层启动：接上偏好与外壳事件，词典就绪后显示界面。登记要在此之前完成。
import { effect, mount, setColorScheme, untracked } from "nsh";
import { bridge, launch, LOCAL_HOST_ID, native, onHost } from "../bridge";
import { i18nReady, t } from "../i18n";
import { appearance, hosts, saveFailure, session, settings, transfers } from "../store";
import { logFailure } from "../store/log";
import { applyAccent } from "../theme";
import { setFileIconPack, setSystemControls, setUiStrings } from "../ui";
import { openCapture } from "./capture";
import { showCompleted, showSettled } from "./notices";
import { openTarget } from "./open";
import { reportCrash } from "./report";
import { CaptureRoot, Root } from "./Root";
import { watchSelections } from "./selections";
import { componentStrings } from "./strings";
import { confirmSwitch } from "./switchHost";
import { toast } from "./toast";
import { appVisible } from "./visibility";

export async function boot(): Promise<void> {
  const capturing = launch.surface === "capture";
  setUiStrings(componentStrings);
  setSystemControls(launch.controls ?? []);
  followAppearance();
  onHost("lifecycle", ({ visible }) => appVisible.set(visible));
  onHost("capture", openCapture);
  if (!capturing) {
    onHost("open", (target) => void openTarget(target));
    onHost("capture.settled", showSettled);
    onHost("notify.completed", showCompleted);
    session.guardSwitch(confirmSwitch);
    watchSelections();
    reportSaveFailures();
    keepScreenOn();
  }

  void session.start();
  // 词典载入失败也要出现界面。
  await i18nReady.catch((error: unknown) => reportCrash("i18n", error));
  mount(capturing ? CaptureRoot : Root);
  announceReady();
}

function followAppearance(): void {
  effect(() => setColorScheme(appearance.colorScheme()));
  effect(() => applyAccent(appearance.shownAccent()));
  effect(() => setFileIconPack(appearance.fileIconPack()));
}

/** 名册取到之后才接唤起：在此之前切换主机，会被随后打开的「上次的主机」盖掉。 */
function announceReady(): void {
  let announced = false;
  effect(() => {
    if (announced || !(hosts.loaded() || session.phase() === "failed")) return;
    announced = true;
    native.app.ready().catch((error: unknown) => logFailure(bridge, "app.ready", error));
  });
}

/** 写入先在界面生效，落盘失败时值已恢复原样，这里说明一次。 */
function reportSaveFailures(): void {
  effect(() => {
    if (saveFailure() === null) return;
    untracked(() => {
      saveFailure.set(null);
      toast.show({ tone: "error", text: t("appSaveFailed") });
    });
  });
}

/** 本机有传输时按设置保持屏幕常亮；别的主机不受手机熄屏影响。 */
function keepScreenOn(): void {
  let on = false;
  effect(() => {
    const wanted =
      appVisible() &&
      session.hostId() === LOCAL_HOST_ID &&
      transfers().count > 0 &&
      settings.flag("download.keep_awake");
    if (wanted === on) return;
    on = wanted;
    native.system.keepAwake({ on }).catch((error: unknown) => logFailure(bridge, "system.keepAwake", error));
  });
}
