import { useState, type SubmitEvent } from "react";
import { accountApi, accountErrorText, type AccountResult } from "@/lib/account/client";
import type { AccountCodeSent, AccountMe } from "@/lib/account/types";
import type { DashboardCtx } from "./context";
import { textOrDash } from "./format";
import type { Failure } from "./resource";
import { Clip, ErrorLine, Panel, Spinner, StatusLine, SubHead, TextField } from "./ui";
import { useCooldown, type Cooldown } from "./useCooldown";

const COOLDOWN_SECONDS = 60;
const EMAIL_PATTERN = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
const CODE_PATTERN = /^\d{6}$/;

type Step = "old" | "new";
type Field = "oldCode" | "email" | "newCode" | "form";

/** 发码结果驱动冷却:成功按固定冷却,429 按服务端 `Retry-After`。 */
function startCooldown(res: AccountResult<AccountCodeSent>, cooldown: Cooldown) {
  if (res.ok) cooldown.start(COOLDOWN_SECONDS);
  else if (res.code === "rate_limited" && res.retryAfter) cooldown.start(res.retryAfter);
}

/**
 * 修改登录邮箱(FluxCloud `/me/email*`):当前邮箱验证码 + 新邮箱 → 向新邮箱发码 → 新邮箱验证码确认。
 * 当前邮箱验证码在第二步只校验不消费,确认时两码一并消费;成功后用响应里的 `AccountMe` 替换上下文。
 */
export default function EmailForm({ ctx }: { ctx: DashboardCtx }) {
  const { me, t, lang, guard, setMe } = ctx;
  const p = t.security.email;

  const [step, setStep] = useState<Step>("old");
  const [oldCode, setOldCode] = useState("");
  const [email, setEmail] = useState("");
  const [newCode, setNewCode] = useState("");
  /** 新邮箱验证码实际发往的地址;第二步与确认都以它为准。 */
  const [sentTo, setSentTo] = useState("");
  const [busy, setBusy] = useState(false);
  const [sending, setSending] = useState<"old" | "new" | null>(null);
  const [problem, setProblem] = useState<{ field: Field; text: string } | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const oldCooldown = useCooldown();
  const newCooldown = useCooldown();

  const fieldError = (field: Field) => (problem?.field === field ? problem.text : null);

  function fail(field: Field, text: string) {
    setProblem({ field, text });
    setStatus(null);
  }

  /** 发码 / 提交失败:401 / 403 交给上层;邮箱被占用换成改邮箱语境的文案。 */
  function failWith(res: Failure, field: Field) {
    if (guard(res)) return;
    fail(field, res.code === "email_taken" ? p.taken : accountErrorText(lang, res.code));
  }

  async function sendOldCode() {
    if (sending || oldCooldown.left > 0) return;
    setSending("old");
    setProblem(null);
    setStatus(null);
    const res = await accountApi<AccountCodeSent>("me/email/code", { method: "POST" });
    setSending(null);
    startCooldown(res, oldCooldown);
    if (!res.ok) return failWith(res, "oldCode");
    setStatus(p.codeSent(me.email));
  }

  /** 向新邮箱发码;第一步提交与第二步「重新发送」共用。 */
  async function sendNewCode(target: string): Promise<boolean> {
    const res = await accountApi<AccountCodeSent>("me/email/code/new", { method: "POST", body: { email: target, code: oldCode } });
    startCooldown(res, newCooldown);
    if (res.ok) return true;
    failWith(res, res.code === "invalid_code" ? "oldCode" : step === "old" ? "email" : "form");
    return false;
  }

  async function resendNewCode() {
    if (sending || busy || newCooldown.left > 0) return;
    setSending("new");
    setProblem(null);
    setStatus(null);
    const ok = await sendNewCode(sentTo);
    setSending(null);
    if (ok) setStatus(p.codeSent(sentTo));
  }

  function backToOld() {
    setStep("old");
    setNewCode("");
    setProblem(null);
    setStatus(null);
  }

  async function submit(e: SubmitEvent<HTMLFormElement>) {
    e.preventDefault();
    if (busy) return;
    if (step === "old") {
      const target = email.trim();
      if (!CODE_PATTERN.test(oldCode)) return fail("oldCode", p.needCode);
      if (!EMAIL_PATTERN.test(target)) return fail("email", p.invalidEmail);
      if (target.toLowerCase() === me.email.toLowerCase()) return fail("email", p.sameEmail);
      setBusy(true);
      setProblem(null);
      setStatus(null);
      // 换了新邮箱就重新计冷却;同一地址仍在冷却内直接进入第二步,不重复发码。
      const ok = target === sentTo && newCooldown.left > 0 ? true : await sendNewCode(target);
      setBusy(false);
      if (!ok) return;
      setSentTo(target);
      setStep("new");
      setStatus(p.codeSent(target));
      return;
    }

    if (!CODE_PATTERN.test(newCode)) return fail("newCode", p.needCode);
    setBusy(true);
    setProblem(null);
    setStatus(null);
    const res = await accountApi<AccountMe>("me/email", { method: "POST", body: { email: sentTo, oldCode, newCode } });
    setBusy(false);
    if (!res.ok) return failWith(res, res.code === "invalid_code" ? "newCode" : "form");
    setStep("old");
    setOldCode("");
    setEmail("");
    setNewCode("");
    setSentTo("");
    setStatus(p.done(res.data.email));
    setMe(res.data);
  }

  const oldCodeLabel = sending === "old" ? p.sending : oldCooldown.left > 0 ? p.resendIn(oldCooldown.left) : p.sendCode;
  const newCodeLabel = sending === "new" ? p.sending : newCooldown.left > 0 ? p.resendIn(newCooldown.left) : p.resend;

  return (
    <div className="space-y-5">
      <SubHead title={p.heading} lede={p.desc} />
      <Panel className="p-4 sm:p-5">
        <form onSubmit={(e) => void submit(e)} noValidate className="flex max-w-[440px] flex-col gap-5">
          <div>
            <p className="mb-2 text-[13px] font-medium">{p.current}</p>
            <p className="text-sm text-muted">
              <Clip text={textOrDash(me.email)} />
            </p>
          </div>

          {step === "old" ? (
            <>
              <div>
                <TextField
                  id="sec-email-old-code"
                  label={p.oldCode}
                  hint={p.oldCodeHint(me.email)}
                  error={fieldError("oldCode")}
                  value={oldCode}
                  inputMode="numeric"
                  autoComplete="one-time-code"
                  maxLength={6}
                  spellCheck={false}
                  onChange={(e) => {
                    setOldCode(e.target.value.replace(/\D/g, "").slice(0, 6));
                    setProblem(null);
                  }}
                />
                <button
                  type="button"
                  onClick={() => void sendOldCode()}
                  disabled={sending !== null || oldCooldown.left > 0}
                  className="btn btn-secondary btn-sm mt-3 disabled:opacity-60"
                >
                  {sending === "old" && <Spinner size={13} />}
                  {oldCodeLabel}
                </button>
              </div>
              <TextField
                id="sec-email-new"
                type="email"
                label={p.next}
                error={fieldError("email")}
                value={email}
                autoComplete="email"
                spellCheck={false}
                maxLength={254}
                onChange={(e) => {
                  setEmail(e.target.value);
                  setProblem(null);
                }}
              />
            </>
          ) : (
            <div>
              <TextField
                id="sec-email-new-code"
                label={p.newCode}
                hint={p.newCodeHint(sentTo)}
                error={fieldError("newCode")}
                value={newCode}
                inputMode="numeric"
                autoComplete="one-time-code"
                maxLength={6}
                spellCheck={false}
                onChange={(e) => {
                  setNewCode(e.target.value.replace(/\D/g, "").slice(0, 6));
                  setProblem(null);
                }}
              />
              <button
                type="button"
                onClick={() => void resendNewCode()}
                disabled={sending !== null || busy || newCooldown.left > 0}
                className="btn btn-secondary btn-sm mt-3 disabled:opacity-60"
              >
                {sending === "new" && <Spinner size={13} />}
                {newCodeLabel}
              </button>
            </div>
          )}

          {/* 第二步才会回报当前邮箱验证码错误(第三步时它可能已过期):退回第一步改。 */}
          {step === "new" && <ErrorLine text={fieldError("oldCode")} />}
          <ErrorLine text={fieldError("form")} />

          <div className="flex flex-col gap-3">
            <div className="flex flex-wrap items-center gap-x-5 gap-y-3">
              <button type="submit" disabled={busy} className="btn btn-primary disabled:opacity-50">
                {busy && <Spinner />}
                {busy ? p.saving : step === "old" ? p.sendNewCode : p.submit}
              </button>
              {step === "new" && (
                <button type="button" onClick={backToOld} disabled={busy} className="link text-[13px]">
                  {p.back}
                </button>
              )}
            </div>
            <StatusLine text={status} />
          </div>
        </form>
      </Panel>
    </div>
  );
}
