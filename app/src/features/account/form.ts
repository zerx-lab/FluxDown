// 账户表单的公共部分：同一时间只跑一个请求，失败写到对应的输入框下。
// 密码与验证码只留在面板的内存里，不进草稿，也不写日志。
import type { Accessor } from "nsh";
import { cleanup, computed, effect, signal, untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { BridgeError } from "../../bridge";
import { t, translate } from "../../i18n";
import { forgetCode, recallCode, rememberCode, restoreCode } from "../../shared/account";
import { RpcError } from "../../shared/reducer";
import type { AccountErrorContext } from "../../shared/settings";
import { accountErrorKey } from "../../shared/settings";
import { session } from "../../store";
import { hostErrorText, type PageHost, type SheetControl, toast, usePageHost } from "../../shell";

export type FieldName = "account" | "email" | "password" | "code" | "newPassword" | "confirm" | "nickname" | "originId";
type Place = FieldName | "form";

/** 错误文案说的是哪个输入框；同一条可能对应不同表单里的不同框，取表单里有的第一个。 */
const PLACES: Partial<Record<string, readonly FieldName[]>> = {
  accountErrorInvalidCredentials: ["password"],
  accountErrorWrongPassword: ["password"],
  accountErrorInvalidCode: ["code"],
  accountErrorEmailTaken: ["email"],
  accountErrorAccountDisabled: ["account", "email"],
  accountOriginIdErrorTaken: ["originId"],
};

export function accountErrorText(error: unknown, context?: AccountErrorContext): string {
  if (error instanceof BridgeError) return hostErrorText("", error);
  const key = accountErrorKey(error, context);
  // 共用词条建议升级套餐，商店版不能这样写。
  return key === "accountErrorDeviceLimit" ? t("appAccountDeviceLimit") : translate(key);
}

/** 没有等到主机的答复，不知道有没有执行。 */
const NO_ANSWER: Partial<Record<string, true>> = { unavailable: true, timeout: true, cancelled: true, internal: true };

export const isCurrentHost = (host: PageHost): boolean => untracked(() => session.hostId()) === host.hostId;

/** 系统确认框、选图打开期间换了主机：说明没有执行并返回 true。 */
export function hostLeft(host: PageHost, action: string): boolean {
  if (isCurrentHost(host)) return false;
  toast.show({ tone: "warning", text: t("appAccountNotSentOn", { action, host: host.name() }) });
  return true;
}

/** 界面已经看不见时的失败说明：写出是哪个操作；期间换了主机的，还写出是哪台主机、有没有执行。 */
export function lateFailureText(host: PageHost, action: string, error: unknown, reason: string): string {
  if (isCurrentHost(host)) return t("appAccountActionFailed", { action, reason });
  const name = host.name();
  if (error instanceof RpcError && error.requestDelivery === "notSent") return t("appAccountNotSentOn", { action, host: name });
  if (error instanceof RpcError && !NO_ANSWER[error.appCode ?? "internal"]) {
    return t("appAccountActionFailedOn", { action, host: name, reason });
  }
  return t("appAccountUnsureOn", { action, host: name });
}

export interface LateReport {
  /** 面板已收起或换了主机，写在面板里的错误没有人看得到。 */
  closed(): boolean;
  /** 面板已收起时用提示条说明并返回 true；还开着时返回 false，由调用方写在面板里。 */
  report(action: string, reason: string): boolean;
  /** 同 `report`，换过主机时还说明是哪台主机、有没有执行。 */
  fail(action: string, error: unknown, reason: string): boolean;
}

/** 在面板组件体内调用。 */
export function createLateReport(sheet: SheetControl): LateReport {
  const host = usePageHost();
  let mounted = true;
  effect(() =>
    cleanup(() => {
      mounted = false;
    }),
  );
  const closed = () => !mounted || !isCurrentHost(host) || !untracked(() => sheet.open);
  const show = (text: string) => toast.show({ tone: "error", text });
  return {
    closed,
    report(action, reason) {
      if (!closed()) return false;
      show(t("appAccountActionFailed", { action, reason }));
      return true;
    },
    fail(action, error, reason) {
      if (!closed()) return false;
      show(lateFailureText(host, action, error, reason));
      return true;
    },
  };
}

export interface Form {
  /** 正在执行的动作；没有时为 null。 */
  running: Accessor<string | null>;
  /** 某个输入框下的错误；`form` 是不属于任何一个框的错误。 */
  error(place: Place): string | null;
  /** 填写内容变了，旧错误不再成立。 */
  clear(place: FieldName): void;
  /** 写上本地检查的结果；没有问题时返回 true。 */
  check(problems: Partial<Record<FieldName, string | null>>): boolean;
  late: LateReport;
  /** 执行一个动作。已有动作在执行时不做任何事；返回是否成功。面板收起后才失败的用提示条说明。 */
  run(action: string, work: () => Promise<void>, on: RunOptions): Promise<boolean>;
}

export interface RunOptions {
  /** 这个动作的名称；默认是整个面板的名称。面板收起后失败时用它说明是哪个操作。 */
  name?: string;
  context?: AccountErrorContext;
  /** 表单里现有的输入框；错误说的是其中哪一个，就写在它下面。 */
  fields: readonly FieldName[];
  /** 换一种说法；默认用账户的共用错误文案。 */
  describe?: (error: unknown) => string;
}

/** 在面板组件体内调用。`name` 是面板提交的操作。 */
export function createForm(sheet: SheetControl, name: () => string): Form {
  const host = usePageHost();
  const late = createLateReport(sheet);
  const running = signal<string | null>(null);
  const errors = signal<Partial<Record<Place, string>>>({});
  return {
    running,
    error: (place) => errors()[place] ?? null,
    clear(place) {
      const { [place]: _, form: __, ...rest } = untracked(errors);
      errors.set(rest);
    },
    check(problems) {
      const found: Partial<Record<Place, string>> = {};
      for (const [place, text] of Object.entries(problems)) if (text) found[place as FieldName] = text;
      errors.set(found);
      const ok = Object.keys(found).length === 0;
      if (!ok) Haptics.notification("error");
      return ok;
    },
    late,
    async run(action, work, { name: own, context, fields, describe }) {
      if (untracked(running) !== null) return false;
      running.set(action);
      errors.set({});
      try {
        await work();
        return true;
      } catch (error) {
        const text = describe?.(error) ?? accountErrorText(error, context);
        if (late.fail(own ?? untracked(name), error, text)) return false;
        const key = error instanceof RpcError ? accountErrorKey(error, context) : "";
        // 登录已失效时面板顶部会提示重新登录，不再说第二遍。
        if (key === "errReasonSessionExpired" && untracked(() => host.data.agentField("session")) === null) return false;
        const place = PLACES[key]?.find((name) => fields.includes(name)) ?? "form";
        errors.set({ [place]: text });
        Haptics.notification("error");
        return false;
      } finally {
        running.set(null);
      }
    },
  };
}

/** 面板里的提交按钮现在不能用：主机连不上，或登录已失效。 */
export const accountBlocked = (host: PageHost): Accessor<boolean> => () =>
  host.data.readonly() || host.data.agentField("session") === null;

interface SentCode {
  /** 发到哪个邮箱；换了邮箱，旧码就不适用。 */
  to: string;
  sentAt: number;
  ttlSeconds: number;
}

export interface CodeClock {
  /** 已经向这个邮箱发过码。过期后仍为 true：过期的码由云端拒绝，输入框不因倒计时消失。 */
  sentTo(email: string): boolean;
  /** 有效期剩余秒数。 */
  remaining(): number;
  /** 多少秒后可以重发。 */
  cooldown(): number;
  begin(to: string, ttlSeconds: number): void;
  clear(): void;
}

/** `memory` 给出时，关掉面板再打开能接着用已发出的验证码（只在内存里记发送时间，不记码）。 */
export function createCodeClock(memory?: { key: string; to: string }): CodeClock {
  const sent = signal<SentCode | null>(null);
  const now = signal(Date.now());
  const recalled = memory === undefined ? null : recallCode(memory.key);
  if (memory !== undefined && recalled !== null) {
    const age = recalled.ttlSeconds - recalled.remaining;
    sent.set({ to: memory.to, ttlSeconds: recalled.ttlSeconds, sentAt: Date.now() - age * 1000 });
  }
  const left = computed(() => {
    const code = sent();
    return code === null ? null : restoreCode(code, now());
  });
  const ticking = computed(() => left() !== null);
  effect(() => {
    if (!ticking()) return;
    const timer = setInterval(() => now.set(Date.now()), 1000);
    cleanup(() => clearInterval(timer));
  });
  return {
    sentTo: (email) => sent()?.to === email,
    remaining: () => left()?.remaining ?? 0,
    cooldown: () => left()?.cooldown ?? 0,
    begin(to, ttlSeconds) {
      const sentAt = Date.now();
      if (memory !== undefined) rememberCode(memory.key, ttlSeconds, sentAt);
      now.set(sentAt);
      sent.set({ to, ttlSeconds, sentAt });
    },
    clear() {
      if (memory !== undefined) forgetCode(memory.key);
      sent.set(null);
    },
  };
}
