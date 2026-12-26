// 应用自身的更新（CONTRACT §3.9）。检查、下载、安装都由外壳进行，界面关掉也不中断；这里跟随状态、转发动作。
import { network, signal, untracked } from "nsh";
import { type AppUpdateStatus, isCancelled, launch, native, onHost } from "../../../bridge";
import { fmt, t } from "../../../i18n";
import { confirm, reasonOf } from "../../../shell";
import { prefs } from "../../../store";

/** 只有 Android 完整版能在应用内更新；其余由商店或侧载工具更新。 */
export const selfUpdating = launch.platform === "android" && launch.flavor === "full";

export type UpdateAction = "status" | "check" | "download" | "cancel" | "install" | "skip" | "channel";

const SKIPPED_PREF = "mobile.update_skipped_version";

const status = signal<AppUpdateStatus | null>(null);
const running = signal<UpdateAction | null>(null);
const failure = signal<string | null>(null);

export const updateStatus = (): AppUpdateStatus | null => status();
/** 正在等外壳回答的动作。 */
export const updateRunning = (): UpdateAction | null => running();
/** 最近一次动作没能进行的原因；更新本身的失败在状态的 `failure` 里。 */
export const updateFailure = (): string | null => failure();

export const isSkipped = ({ latestVersion }: AppUpdateStatus): boolean =>
  latestVersion !== "" && prefs.get(SKIPPED_PREF, "") === latestVersion;

/** 有新版本，用户没有跳过它，也没在安装：设置标签上的圆点。 */
export function updateWaiting(): boolean {
  const now = status();
  return now !== null && now.hasUpdate && now.phase !== "installing" && !isSkipped(now);
}

/** 登记时调用一次。 */
export function followAppUpdate(): void {
  if (!selfUpdating) return;
  onHost("update.changed", (next) => status.set(next));
  void loadUpdate();
}

export const loadUpdate = (): Promise<void> => act("status", native.update.status);
export const checkUpdate = (): Promise<void> => act("check", native.update.check);
export const cancelUpdate = (): Promise<void> => act("cancel", native.update.cancel);
export const setUpdateChannel = (channel: string): Promise<void> => act("channel", () => native.update.setChannel({ channel }));

export const skipUpdate = (version: string): Promise<void> =>
  act("skip", async () => {
    await native.update.skip({ version });
  });

export const downloadUpdate = (): Promise<void> =>
  act("download", async () => ((await meteredAllowed()) ? native.update.download() : undefined));

/** 装已下载的包；还没下载完时外壳先下载。`chooser`：由用户换一个安装程序。 */
export const installUpdate = (chooser = false): Promise<void> =>
  act("install", async () => {
    const { result, activeDownloads = 0 } = await native.update.install({ chooser });
    if (result !== "needsConfirm") return;
    const choice = await confirm({
      title: t("mobileUpdateInterruptTitle"),
      message: t("mobileUpdateInterruptMessage", { n: activeDownloads }),
      actions: [{ id: "install", label: t("mobileUpdateInstallButton") }],
    });
    // 被拒绝时原因随状态推来，不用看返回值。
    if (choice === "install") await native.update.install({ chooser, confirmed: true });
  });

/** 下载可能持续几分钟，期间仍要能取消；其余动作一次一个。 */
async function act(action: UpdateAction, call: () => Promise<AppUpdateStatus | undefined | void>): Promise<void> {
  if (action !== "cancel" && untracked(running) !== null) return;
  running.set(action);
  failure.set(null);
  try {
    const next = await call();
    if (next) status.set(next);
  } catch (error) {
    if (!isCancelled(error)) failure.set(reasonOf(error));
  } finally {
    if (untracked(running) === action) running.set(null);
  }
}

async function meteredAllowed(): Promise<boolean> {
  if (!untracked(network).expensive) return true;
  const size = fmt.bytes(untracked(status)?.assetSize ?? 0);
  const choice = await confirm({
    title: t("mobileUpdateMeteredTitle"),
    message: t("mobileUpdateMeteredMessage", { size }),
    actions: [{ id: "download", label: t("downloadUpdate", { size }) }],
  });
  return choice === "download";
}
