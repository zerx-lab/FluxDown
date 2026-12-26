// 云端推送的状态与动作，都针对页面所属的主机。状态全部来自快照里的 `cloudNotify`；渠道按账号保存，上报与隐私开关按主机保存。
import { untracked } from "nsh";
import { fmt, t, translate } from "../../i18n";
import type { CloudNotifyChannelDto, CloudNotifyOverviewDto, CloudNotifyStateDto } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { CLOUD_EVENTS, notifyErrorText, privacyFieldKeys } from "../../shared/webhooks";
import { confirm, type PageHost, reasonOf } from "../../shell";
import { accountErrorText } from "../account/form";
import type { Edits } from "./data";

const OFF: CloudNotifyStateDto = { reporting: false, includeUrl: false, includeSaveDir: false };

export const pushState = (host: PageHost): CloudNotifyStateDto => host.data.agentField("cloudNotify") ?? OFF;
export const overview = (host: PageHost): CloudNotifyOverviewDto | null => pushState(host).overview ?? null;

/** 测试通知到了云端，但渠道没有送达。 */
class TestFailure extends Error {}

export const pushErrorText = (host: PageHost) => (error: unknown): string => {
  if (error instanceof TestFailure) return t("cloudNotifyTestFail", { error: error.message });
  if (!(error instanceof RpcError) || error.is("unavailable") || error.is("timeout")) return accountErrorText(error);
  const { key, params } = notifyErrorText(error.reason, reasonOf(error, host.name()), untracked(() => overview(host))?.maxChannels ?? 0);
  return translate(key, params);
};

/** 会发送的内容，如「文件名 · 大小 · 状态」。 */
export const sentFields = (includeUrl: boolean, includeSaveDir: boolean): string =>
  privacyFieldKeys(includeUrl, includeSaveDir)
    .map((key) => translate(key))
    .join(" · ");

export function eventName(wire: string): string {
  const known = CLOUD_EVENTS.find((event) => event.wire === wire);
  return known === undefined ? wire : translate(known.labelKey);
}

/** 云端的 RFC 3339 时间；没有或无法解析时为空串。 */
export function timeAgo(iso: string | null | undefined): string {
  const at = iso ? Date.parse(iso) : Number.NaN;
  return Number.isNaN(at) ? "" : fmt.relative(at / 1000);
}

/** 上报开关。开启前写明哪台主机会发送哪些内容。 */
export async function setReporting(host: PageHost, edits: Edits, next: boolean): Promise<void> {
  if (next) {
    const { includeUrl, includeSaveDir } = untracked(() => pushState(host));
    const name = host.name();
    const agreed = await confirm({
      title: t("appPushConsentTitle", { host: name }),
      message: t("appPushConsentMessage", { host: name, fields: sentFields(includeUrl, includeSaveDir) }),
      actions: [{ id: "go", label: t("cloudNotifyConsentConfirm") }],
    });
    if (agreed === null) return;
  }
  await edits.set("reporting", next, () => host.rpc.agent.cloudNotify.setReporting({ enabled: next }));
}

export type PrivacyRow = "includeUrl" | "includeSaveDir";

/** 主机同时保存两个开关，所以带上另一个此刻显示的值。 */
export async function setPrivacy(host: PageHost, edits: Edits, row: PrivacyRow, next: boolean): Promise<void> {
  const shown = untracked(() => {
    const { includeUrl, includeSaveDir } = pushState(host);
    return { includeUrl: edits.value("includeUrl", includeUrl), includeSaveDir: edits.value("includeSaveDir", includeSaveDir) };
  });
  await edits.set(row, next, () => host.rpc.agent.cloudNotify.setPrivacy({ ...shown, [row]: next }));
}

export async function sendTest(host: PageHost, channel: Pick<CloudNotifyChannelDto, "id">): Promise<void> {
  const result = await host.rpc.agent.cloudNotify.testChannel({ id: channel.id });
  if (!result.success) throw new TestFailure(result.error ?? "");
}
