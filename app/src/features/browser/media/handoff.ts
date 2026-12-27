// 网页触发的下载：一次处理一个，按先后打开新建下载；引擎取不到的说明原因（DESIGN §16.3）。
import { cleanup, effect, untracked } from "nsh";
import { BridgeError, bridge, type CaptureRequest, native } from "../../../bridge";
import { t } from "../../../i18n";
import { formatDialogBytes } from "../../../shared/downloads";
import { appVisible, confirm, openCapture, openOutside, reasonOf, showSettled, toast, usePageActive } from "../../../shell";
import { logFailure } from "../../../store/log";
import { isPage, siteOf } from "../address";
import { tabs } from "../tabs";

interface Waiting {
  tabId: string;
  request: CaptureRequest;
}

/** 同一个网页还有这么多个在等，就先问要不要继续。 */
const MANY = 3;

let waiting: Waiting[] = [];
let handling = false;
/** 用户上次选择继续时剩下的个数。没有变少，说明网页还在不停发起，再问一次。 */
let agreed = 0;
/** 正看着的浏览器页；为 null 时用户在别处。 */
let watcher: symbol | null = null;
/** 收回「有下载等你确认」那条提示。 */
let revokeNotice = () => {};

/**
 * 每个请求处理完都发 `capture.done`。标签页关了也照常处理：下载弹窗常在发起之后关掉自己。
 * 服务器答复得慢，用户可能已经离开浏览器：不打断他在做的事，先提示；没理会的留到回来时处理。
 */
export function receiveDownload(tabId: string, request: CaptureRequest): void {
  waiting.push({ tabId, request });
  if (watcher !== null) {
    handleWaiting();
  } else if (!handling) {
    revokeNotice = toast.showRevocable({
      text: t("appWebDownloadsWaiting", { n: waiting.length }),
      action: { label: t("appView"), onPress: handleWaiting },
    });
  }
}

/** 在浏览器页的组件体内调用。 */
export function watchDownloads(): void {
  const active = usePageActive();
  const page = Symbol("browser page");
  // 窗口宽窄变化时新页面可能先出现，只撤掉自己。
  const leave = () => {
    if (watcher === page) watcher = null;
  };
  effect(() => {
    // 从浏览器退到后台不算离开：到了就打开面板，回来时已经在那里。
    if (!appVisible()) return;
    if (active()) {
      watcher = page;
      untracked(handleWaiting);
    } else {
      leave();
    }
  });
  cleanup(leave);
}

function handleWaiting(): void {
  if (handling || waiting.length === 0) return;
  revokeNotice();
  void handleAll();
}

async function handleAll(): Promise<void> {
  handling = true;
  try {
    for (let next = waiting.shift(); next !== undefined; next = waiting.shift()) {
      await handle(next.request);
      await offerToStop();
    }
  } finally {
    handling = false;
    agreed = 0;
  }
}

function handle(request: CaptureRequest): Promise<void> {
  const { failure, file, links } = request;
  if (file) return confirmFile(request, file);
  if (failure?.code === "unsupported" && links.length === 0) {
    return explain(request, reasonOf(new BridgeError(failure.code, failure.message, undefined, failure.text)));
  }
  // NSH 的类型库没有 `Promise.withResolvers`。
  return new Promise((resolve) => openCapture(request, { wait: true, onClosed: resolve }));
}

/** 只有网页里才有的文件：外壳已经在取，只问要不要。它总是存在这部手机上，没有别的可选。 */
async function confirmFile(request: CaptureRequest, { name, size, inAppFolder }: NonNullable<CaptureRequest["file"]>): Promise<void> {
  const message = t("appWebFileMessage", { name, size: formatDialogBytes(size) });
  const choice = await confirm({
    title: t("appWebFileTitle"),
    message: inAppFolder ? `${message}\n\n${t("appGuideNow")}` : message,
    actions: [{ id: "save", label: t("rssActionDownload") }],
  });
  if (choice === null) {
    dismiss(request);
    return;
  }
  try {
    showSettled({ result: "created", ...(await native.browser.saveFile({ id: request.id })), target: null });
  } catch (error) {
    toast.show({ tone: "error", text: reasonOf(error) });
    dismiss(request);
  }
}

/** 没能从网页里取到的文件：可以换系统浏览器打开同一个网页。 */
async function explain(request: CaptureRequest, message: string): Promise<void> {
  const { referer } = request;
  if (referer === null || !isPage(referer)) {
    toast.show({ tone: "warning", text: message });
  } else {
    const choice = await confirm({
      title: t("appIncomingWebOnly"),
      message,
      actions: [{ id: "open", label: t("appIncomingOpenPage") }],
    });
    if (choice === "open") void openOutside(referer);
  }
  dismiss(request);
}

function dismiss({ id, file }: CaptureRequest): void {
  if (file) native.browser.discardFile({ id }).catch((error: unknown) => logFailure(bridge, "browser.discardFile", error));
  else native.capture.done({ id, result: "dismissed" }).catch((error: unknown) => logFailure(bridge, "capture.done", error));
}

/** 网页一次发起很多个时，不用逐个关掉。 */
async function offerToStop(): Promise<void> {
  const tabId = waiting[0]?.tabId;
  const left = waiting.filter((item) => item.tabId === tabId).length;
  if (tabId === undefined || left < MANY || left < agreed) return;
  const choice = await confirm({
    title: t("appFloodTitle", { n: left }),
    message: t("appFloodMessage", { site: siteOfTab(tabId) }),
    actions: [{ id: "continue", label: t("appFloodContinue") }],
  });
  if (choice === "continue") {
    agreed = left;
    return;
  }
  const skipped = waiting.filter((item) => item.tabId === tabId);
  waiting = waiting.filter((item) => item.tabId !== tabId);
  for (const { request } of skipped) dismiss(request);
}

/** 确认框里写的发起者；还没有打开网页时写「这个网页」。 */
export function siteOfTab(tabId: string): string {
  return siteOf(tabs().find(({ id }) => id === tabId)?.url ?? "") || t("appExternalThisPage");
}
