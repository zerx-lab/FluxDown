// 种子文件与磁力、eD2K 链接的新建来源。
import { BridgeError, isCancelled, native, type TorrentToken } from "../../bridge";
import { toRpcError } from "../../bridge/error";
import type { TorrentSubmitResult } from "../../bridge/types";
import { t } from "../../i18n";
import { METHOD } from "../../shared/protocol";
import { type IntakeCheck, type NewTaskItem, reasonOf, registerLinkScheme, registerNewTaskSource } from "../../shell";

const itemOf = ({ token, name, size }: TorrentToken): NewTaskItem => ({ key: token, name, size });

/** 选过的文件由外壳按令牌保管，内容不进界面。 */
async function pick(): Promise<NewTaskItem[]> {
  try {
    return (await native.files.pickTorrents()).files.map(itemOf);
  } catch (error) {
    if (isCancelled(error)) return [];
    throw error;
  }
}

type Failure = TorrentSubmitResult["failed"][number];

/** 主机关掉 BT 后会拒绝磁力与种子，eD2K 不受影响。 */
const btOff: IntakeCheck = ({ name, config }) =>
  config["bt_enabled"] === "false" ? { text: t("appBtOffOnHost", { host: name }), page: "bt", focus: "bt_enabled" } : null;

/** 发出后没有得到答复。外壳对同一个文件只发一次，再提交只会得到同样的回答。 */
const isUnanswered = ({ code, message, text, data }: Failure): boolean =>
  toRpcError(new BridgeError(code, message, data), METHOD.DAEMON_TASK_CREATE_MANY).reason === "rpcReplyLost" ||
  text === t("torrentImportUnconfirmed");

/** 单个种子失败的原因：外壳读文件或主机建任务时给出。 */
function torrentReason(failure: Failure): string {
  const { name, code, message, text, data } = failure;
  if (isUnanswered(failure)) return t("appTorrentUnanswered", { name });
  if (text !== undefined) return text;
  const error = new BridgeError(code, message, data);
  // 主机说明了具体原因时，不按错误码猜。
  if (toRpcError(error, METHOD.DAEMON_TASK_CREATE_MANY).reason !== undefined) return reasonOf(error);
  switch (code) {
    case "ioError":
    case "permissionDenied":
    case "notFound":
      return t("torrentImportReadFailed", { name });
    case "timeout":
      return t("torrentImportUnconfirmed");
    case "invalidArgument":
      return t("torrentImportNotTorrent", { name });
    default:
      return reasonOf(error);
  }
}

function describe(error: unknown): string {
  if (error instanceof BridgeError && error.code === "timeout" && error.text === null) return t("torrentImportUnconfirmed");
  return reasonOf(error);
}

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerNewTaskSource({
    id: "torrent",
    label: () => t("appTorrentFile"),
    icon: "file-plus",
    pick,
    fromCapture: (request) => request.torrentTokens.map(itemOf),
    problem: btOff,
    submit: async (items, options) => {
      if (items.length === 0) return { created: [], failed: [] };
      try {
        const result = await native.files.submitTorrents({ ...options, tokens: items.map(({ key }) => key) });
        return {
          created: result.created,
          failed: result.failed.map((failure) => ({
            name: failure.name,
            message: torrentReason(failure),
            spent: isUnanswered(failure),
          })),
        };
      } catch (error) {
        const message = describe(error);
        return { created: [], failed: items.map(({ name }) => ({ name, message })) };
      }
    },
  });
  registerLinkScheme({ scheme: "magnet:", label: () => t("appMagnetLink"), icon: "magnet", problem: btOff });
  registerLinkScheme({ scheme: "ed2k:", label: () => t("appEd2kLink"), icon: "link" });
}
