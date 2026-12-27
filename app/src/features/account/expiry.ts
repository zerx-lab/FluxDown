// 登录失效：发现、提示、重新登录。用户自己退出或注销不算。
import { effect, signal, untracked } from "nsh";
import { t, translate } from "../../i18n";
import { sessionRevokedKey } from "../../shared/account";
import type { AgentSessionDto, ErrorReason } from "../../shared/protocol";
import { confirm, router, toast } from "../../shell";
import { agentField, session } from "../../store";

/** 上次登录失效的原因；重新登录、切换主机后清除。`reason` 为 null：应用在后台时发生，原因没有传过来。 */
export const ended = signal<{ reason: ErrorReason | null } | null>(null);

/** 登录框预填的账号。只在内存里，不写入本机偏好。 */
export const lastAccount = signal("");

export const endedText = (reason: ErrorReason | null): string =>
  reason === null ? t("errReasonSessionExpired") : translate(sessionRevokedKey(reason));

/** 当前打开、需要登录的面板；重新登录叠在它上面，填到一半的内容还在。 */
let inPlace: (() => void) | null = null;

export function holdSignIn(open: () => void): () => void {
  inPlace = open;
  return () => {
    if (inPlace === open) inPlace = null;
  };
}

export function requestSignIn(): void {
  if (inPlace !== null) inPlace();
  else router.present({ name: "signIn" });
}

/** 用户正在退出或注销，会话消失是预期的结果。 */
let leaving = false;

export async function leave(work: () => Promise<unknown>): Promise<void> {
  leaving = true;
  try {
    await work();
  } catch (error) {
    leaving = false;
    throw error;
  }
}

let hostId = "";
let signedIn = false;
let handledSeq = 0;

function observe(host: string, current: AgentSessionDto | null, revoked: { seq: number; reason: ErrorReason } | null): void {
  if (host !== hostId) {
    hostId = host;
    signedIn = false;
    handledSeq = 0;
    ended.set(null);
  }
  if (current !== null) {
    if (!signedIn) leaving = false;
    signedIn = true;
    lastAccount.set(current.user.email);
    ended.set(null);
    return;
  }
  if (!signedIn) return;
  signedIn = false;
  const reason = revoked !== null && revoked.seq !== handledSeq ? revoked.reason : null;
  handledSeq = revoked?.seq ?? 0;
  if (leaving) {
    leaving = false;
    return;
  }
  ended.set({ reason });
  void announce(host, reason);
}

async function announce(host: string, reason: ErrorReason | null): Promise<void> {
  // 期间换了主机就不再打开：登录会落到另一台主机上。
  const signIn = () => {
    if (untracked(() => session.hostId()) === host) requestSignIn();
  };
  if (reason === null) {
    toast.show({ tone: "warning", text: endedText(null), action: { label: t("accountLogin"), onPress: signIn } });
    return;
  }
  const chosen = await confirm({
    title: t("mobileSessionRevokedTitle"),
    message: endedText(reason),
    actions: [{ id: "signIn", label: t("accountLogin") }],
  });
  if (chosen !== null) signIn();
}

export function watchSession(): void {
  effect(() => {
    const host = session.hostId();
    const current = agentField("session");
    const revoked = session.revoked();
    // 还没有快照。
    if (current === undefined) return;
    untracked(() => observe(host, current, revoked));
  });
}
