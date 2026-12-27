// 账户测试的公共部分：能应答账户方法的假主机，会话变化经事件推回界面。
import { createFakeHost } from "../../../bridge/fake/host";
import type { PickedImage } from "../../../bridge/types";
import type { AgentSessionDto, CloudDevice, CloudOrder, CloudPlan, CloudUser } from "../../../shared/protocol";
import { openFixture, openUnqueued, type Shell } from "../../../shell/__tests__/harness";

export const user: CloudUser = {
  id: "u1",
  email: "zero@example.com",
  nickname: "零",
  plan: "free",
  status: "active",
  createdAt: "2026-01-02T00:00:00Z",
  lastLoginAt: null,
  originId: 123456,
  originIdChanged: false,
  membershipOrdinal: null,
  hasPassword: true,
  avatarUrl: null,
};

export const device = (id: string, patch: Partial<CloudDevice> = {}): CloudDevice => ({
  id,
  deviceId: `dev-${id}`,
  name: id,
  platform: "windows",
  createdAt: "2026-01-02T00:00:00Z",
  lastSeenAt: "2026-12-20T00:00:00Z",
  lastIp: null,
  appVersion: "1.0.0",
  isOnline: false,
  isCurrent: false,
  ...patch,
});

const phone = device("手机", { platform: "android", isCurrent: true, isOnline: true });

export const signedIn = (patch: Partial<AgentSessionDto> = {}): AgentSessionDto => ({
  user,
  entitlements: { maxDevices: 10, maxOnlineDevices: 2, originIdEdit: true },
  currentPlan: null,
  activeSubscription: null,
  device: phone,
  ...patch,
});

export const plan = (code: string, patch: Partial<CloudPlan> = {}): CloudPlan => ({
  code,
  name: code,
  description: "",
  badge: null,
  icon: "crown",
  color: "",
  badgeStyle: "plain",
  badgeColor: "",
  badgeNumbered: false,
  badgeNumberDigits: 1,
  priceMinor: 9900,
  currency: "CNY",
  highlights: [],
  entitlements: {},
  sort: 10,
  campaign: null,
  purchasable: true,
  billingPeriodDays: null,
  ...patch,
});

export const order = (orderNo: string, patch: Partial<CloudOrder> = {}): CloudOrder => ({
  orderNo,
  planCode: "pro",
  planName: "专业版",
  status: "pending",
  amountMinor: 9900,
  listPriceMinor: 9900,
  creditMinor: 0,
  upgradeFromPlan: null,
  currency: "CNY",
  campaignName: null,
  stageLabel: null,
  referralCode: null,
  referralDiscountMinor: 0,
  codeUrl: `weixin://pay/${orderNo}`,
  createdAt: new Date().toISOString(),
  paidAt: null,
  expiresAt: new Date(Date.now() + 600_000).toISOString(),
  ...patch,
});

export interface Opened extends Shell {
  /** 让主机换成这个会话。 */
  setSession(session: AgentSessionDto | null): void;
  /** 云端撤销会话，与引擎发出的次序相同。 */
  revoke(reason: "passwordChanged" | "sessionExpired"): void;
  /** 点了「书房 NAS」的通知；旧会话关闭后完成。 */
  moveToNas(): Promise<void>;
}

export interface OpenOptions {
  /** 启动时的当前主机，缺省为本机。 */
  hostId?: string;
  session?: AgentSessionDto | null;
  devices?: CloudDevice[];
  entry?: "account" | "store";
  /** 系统选图返回的图片。 */
  picked?: PickedImage;
  /** 要在确认框开着时推送：推送等框关闭才算送达，公共夹具逐条等待会卡住。 */
  pushWhileAsking?: boolean;
}

export async function openAccount(options: OpenOptions = {}): Promise<Opened> {
  const { picked, hostId } = options;
  const fake = createFakeHost({ currentId: hostId });
  if (picked !== undefined) fake.handlers["image.pickAvatar"] = async () => picked;
  const close = fake.handlers["session.close"];
  const left = new Promise<void>((resolve) => {
    fake.handlers["session.close"] = async (args) => {
      const result = await close(args);
      resolve();
      return result;
    };
  });
  const core = fake.core(hostId);
  core.replace({
    ...core.snapshot,
    session: options.session ?? null,
    cloudConnection: { state: "connected" },
    cloudDevices: options.devices ?? [phone],
  });
  const ok = { ok: true };
  const setSession = (session: AgentSessionDto | null) => core.push({ type: "sessionChanged", data: session });
  const profile = () => {
    const current = core.snapshot.session ?? signedIn();
    return { ...current.user, entitlements: current.entitlements, currentPlan: null, purchaseCreditMinor: 0, activeSubscription: current.activeSubscription };
  };
  core.respond("agent.auth.refreshProfile", profile);
  core.respond("agent.device.list", () => ({ devices: core.snapshot.cloudDevices }));
  core.respond("agent.auth.login", () => {
    setSession(signedIn());
    return { status: "ok", session: signedIn() };
  });
  core.respond("agent.auth.logout", () => {
    setSession(null);
    return ok;
  });
  core.respond("agent.profile.deleteAccount", () => {
    setSession(null);
    return ok;
  });

  const entry = `./fixtures/${options.entry ?? "account"}.tsx`;
  const shell = await (options.pushWhileAsking ? openUnqueued : openFixture)(fake, entry, { height: 2400 });
  return {
    ...shell,
    setSession,
    revoke: (reason) => core.push({ type: "sessionRevoked", data: reason }, { type: "sessionChanged", data: null }),
    moveToNas() {
      fake.emit("open", { target: "downloads", hostId: "nas" });
      return left;
    },
  };
}
