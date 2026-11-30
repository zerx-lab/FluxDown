/**
 * 推广链接 `/pricing/?ref=<CODE>[&plan=<planCode>]` 的解析与暂存。
 * `ref` 经规范化并通过 `^[A-Z0-9]{4,16}$` 校验后写入 sessionStorage，购买对话框据此预填推荐码；
 * `plan` 只作为"自动打开哪个套餐的购买对话框"的提示，是否可购买由调用方对照目录判断。
 */

const STORAGE_KEY = "fluxdown.referralCode";
const CODE_RE = /^[A-Z0-9]{4,16}$/;

/** 与 FluxCloud `referral::normalize_code` 同口径。 */
export const normalizeCode = (raw: string) => raw.trim().toUpperCase();

/** 推荐码规范化后是否合法（4~16 位 `[A-Z0-9]`）。 */
export const isValidReferralCode = (normalized: string) => CODE_RE.test(normalized);

export interface ReferralLink {
  /** 规范化且合法的推荐码；缺失或不合法为 null。 */
  code: string | null;
  /** 链接指定的套餐编码（原样 trim，未做存在性校验）；缺失为 null。 */
  plan: string | null;
}

/** 纯函数：从 `location.search` 解析推广链接参数。 */
export function parseReferralLink(search: string): ReferralLink {
  const params = new URLSearchParams(search);
  const code = normalizeCode(params.get("ref") ?? "");
  const plan = (params.get("plan") ?? "").trim();
  return { code: isValidReferralCode(code) ? code : null, plan: plan || null };
}

/** 解析当前页面的推广链接；合法的推荐码写入 sessionStorage（存储不可用时静默跳过）。 */
export function readReferralLink(): ReferralLink {
  const link = parseReferralLink(window.location.search);
  if (link.code) {
    try {
      window.sessionStorage.setItem(STORAGE_KEY, link.code);
    } catch {
      // 隐私模式 / 存储被禁用：本次访问内不暂存，不影响手动填写
    }
  }
  return link;
}

/** 读取已暂存的推荐码；无、不合法或存储不可用时返回空串。 */
export function storedReferralCode(): string {
  try {
    const code = normalizeCode(window.sessionStorage.getItem(STORAGE_KEY) ?? "");
    return isValidReferralCode(code) ? code : "";
  } catch {
    return "";
  }
}
