// 账户页的判定：显示名、会员状态、额度。
import type { AgentSessionDto, CloudDevice, CloudUser, Entitlements } from "../../shared/protocol";

const FREE_PLAN = "free";

export const displayName = (user: Pick<CloudUser, "nickname" | "email">): string => user.nickname.trim() || user.email;

/** 没有头像时显示的一个字。 */
export const initialOf = (name: string): string => ([...name.trim()][0] ?? "?").toUpperCase();

export type Membership =
  | { kind: "free" }
  /** 永久套餐。 */
  | { kind: "lifetime"; name: string }
  /** 周期会员卡生效中。 */
  | { kind: "card"; name: string; endsAt: number }
  | { kind: "expired"; name: string; endsAt: number };

/** 本机资料可能还没刷新，所以会员卡是否到期按时间判断，不只看有没有。 */
export function membershipOf(session: AgentSessionDto, now: number): Membership {
  const card = session.activeSubscription;
  if (card) {
    const endsAt = Date.parse(card.endsAt);
    if (!Number.isNaN(endsAt)) return { kind: endsAt > now ? "card" : "expired", name: card.planName, endsAt };
  }
  const { plan } = session.user;
  if (plan === "" || plan === FREE_PLAN) return { kind: "free" };
  return { kind: "lifetime", name: session.currentPlan?.name ?? plan };
}

export type QuotaId = "devices" | "online" | "pushMonthly" | "pushChannels";

export interface Quota {
  id: QuotaId;
  /** null 表示不限。 */
  limit: number | null;
  /** null 表示现在不知道，或在别的页面显示。 */
  used: number | null;
}

/** 云端约定 0 为不限；旧云端没有下发的额度不显示。 */
export function quotasOf(entitlements: Entitlements, devices: readonly CloudDevice[], presenceKnown: boolean): Quota[] {
  const quotas: Quota[] = [];
  const add = (id: QuotaId, key: string, used: number | null) => {
    const value = entitlements[key];
    if (typeof value === "number" && value >= 0) quotas.push({ id, limit: value === 0 ? null : value, used });
  };
  // 官网账户中心的浏览器会话不占设备数。
  add("devices", "maxDevices", devices.filter((device) => device.platform !== "web").length);
  add("online", "maxOnlineDevices", presenceKnown ? devices.filter((device) => device.isOnline).length : null);
  if (entitlements.notifyEnabled !== false) {
    add("pushMonthly", "notifyMonthlyQuota", null);
    add("pushChannels", "notifyMaxChannels", null);
  }
  return quotas;
}
