/**
 * CNB（cnb.cool）Release 附件：大陆访客的首选下载源，发版后由 .github/actions/cnb-mirror 从 GitHub 同步。
 * 公开仓库的附件匿名可下、支持 Range、不收流量费；固定地址 302 到短期有效的 asset.cnb.cool。
 * 缺文件时只有 HEAD 返回 404（GET 仍先 302），所以签发前必须用 HEAD 确认存在且大小一致。
 */
import { createMirrorProbe } from "./download-probe";

const RELEASE_BASE = "https://cnb.cool/zerx-lab/FluxDown/-/releases/download";
/** 站外服务，中断时要尽快回落：确认存在的结果只缓存 5 分钟（自有 OSS 为 1 小时）。 */
const PRESENT_TTL_MS = 5 * 60_000;

export function cnbDownloadUrl(tag: string, name: string): string {
  return `${RELEASE_BASE}/${encodeURIComponent(tag)}/${encodeURIComponent(name)}`;
}

/** 按 `cnbDownloadUrl` 的地址探测附件是否存在且大小与 GitHub 资产一致。 */
export const cnbHasAsset = createMirrorProbe((url) => url, undefined, Date.now, 256, PRESENT_TTL_MS);
