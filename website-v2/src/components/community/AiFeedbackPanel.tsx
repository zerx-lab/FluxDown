/**
 * 反馈页内嵌的 Cloud 侧网页 AI 反馈工作区：
 * - 复用 `useAssistant` + `ChatArea`（锁定 `kind: "feedback"`），让用户直接在反馈页与 AI 对话、起草问题单并确认提交；
 * - 确认后的问题单进入 FluxCloud 后台审核队列（`pending_review`），审核通过后自动发布到 GitHub；
 * - 右侧同步展示「我的反馈单」（`GET /api/account/ai/issues`），实时跟踪草稿 / 待审核 / 已发布 / 未采纳状态。
 */
import { useCallback, useEffect, useRef, useState } from "react";
import {
  Bot, ExternalLink, FileText, LogIn, Maximize2, MessageSquare, RefreshCw, SquarePen, TriangleAlert,
} from "lucide-react";
import type { Lang } from "@/i18n/config";
import { assistant, type AssistantMessages } from "@/i18n/messages/assistant";
import { feedback, type FeedbackMessages } from "@/i18n/messages/feedback";
import { href } from "@/i18n/routing";
import { accountApi, accountErrorText, accountHref, hasSignedInHint } from "@/lib/account/client";
import type { AiConfig, AiIssue, AiIssuePage } from "@/lib/account/types";
import { formatDay, lookup } from "@/components/account/dashboard/format";
import type { Failure, Guard } from "@/components/account/dashboard/resource";
import { DisabledState } from "@/components/account/dashboard/states";
import { Panel, Skeleton } from "@/components/account/dashboard/ui";
import ChatArea from "@/components/assistant/ChatArea";
import { StatePanel, UnavailableState } from "@/components/assistant/parts";
import { useAssistant } from "@/components/assistant/useAssistant";

type Phase =
  | { kind: "signin" }
  | { kind: "loading" }
  | { kind: "ready"; config: AiConfig }
  | { kind: "disabled" }
  | { kind: "error"; code: string };

interface IssuesState {
  status: "loading" | "ready" | "error";
  items: AiIssue[];
  errorCode: string | null;
}

const STATUS_TONE: Record<string, string> = {
  draft: "border-line bg-inset text-muted",
  pending_review: "border-accent/40 bg-accent-soft text-accent-ink",
  submitted: "border-emerald-500/35 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
  rejected: "border-danger/35 bg-danger/10 text-danger",
  discarded: "border-line bg-inset text-subtle",
  failed: "border-danger/35 bg-danger/10 text-danger",
};

function FeedbackSteps({ ft }: { ft: FeedbackMessages }) {
  return (
    <ol className="mb-6 grid gap-3 sm:grid-cols-3">
      {ft.ai.steps.map((step, index) => (
        <li key={step.title} className="flex items-start gap-3 border border-line bg-elev px-4 py-3.5">
          <span className="grid size-6 shrink-0 place-items-center rounded-full bg-accent-soft font-mono text-[12px] font-semibold text-accent-ink">
            {index + 1}
          </span>
          <div className="min-w-0">
            <p className="text-[13.5px] font-semibold leading-snug">{step.title}</p>
            <p className="mt-0.5 text-[12.5px] leading-relaxed text-muted">{step.desc}</p>
          </div>
        </li>
      ))}
    </ol>
  );
}

function MyIssuesPanel({
  lang, ft, at, issues, onRefresh, onOpenSession,
}: {
  lang: Lang;
  ft: FeedbackMessages;
  at: AssistantMessages;
  issues: IssuesState;
  onRefresh: () => void;
  onOpenSession: (sessionId: string) => void;
}) {
  return (
    <Panel className="flex h-[calc(100dvh-var(--header-h)-14rem)] min-h-[420px] max-h-[680px] flex-col">
      <header className="flex items-center justify-between gap-2 border-b border-line px-4 py-3">
        <div className="flex items-center gap-2">
          <FileText size={15} aria-hidden className="text-muted" />
          <h3 className="text-[14px] font-semibold tracking-tight">{ft.ai.myIssuesTitle}</h3>
        </div>
        <button
          type="button"
          onClick={onRefresh}
          disabled={issues.status === "loading"}
          className="inline-flex items-center gap-1 rounded px-2 py-1 text-[12px] text-muted transition-colors hover:bg-inset hover:text-fg disabled:opacity-50"
        >
          <RefreshCw size={12} aria-hidden className={issues.status === "loading" ? "animate-spin" : undefined} />
          {ft.ai.refresh}
        </button>
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto p-3">
        {issues.status === "loading" && issues.items.length === 0 ? (
          <div className="space-y-2.5" aria-busy="true">
            <Skeleton className="h-20 w-full" />
            <Skeleton className="h-20 w-full" />
          </div>
        ) : issues.status === "error" ? (
          <div className="px-2 py-6 text-center">
            <p className="text-[13px] text-muted">
              {ft.ai.myIssuesError} · {accountErrorText(lang, issues.errorCode ?? "fallback")}
            </p>
            <button type="button" onClick={onRefresh} className="btn btn-secondary btn-sm mt-3">
              {at.sidebar.retry}
            </button>
          </div>
        ) : issues.items.length === 0 ? (
          <div className="px-2 py-8 text-center">
            <p className="text-[13.5px] font-medium text-fg">{ft.ai.myIssuesEmptyTitle}</p>
            <p className="mt-1.5 text-[12.5px] leading-relaxed text-muted">{ft.ai.myIssuesEmptyDesc}</p>
          </div>
        ) : (
          <ul className="space-y-2.5">
            {issues.items.map((item) => {
              const kindLabel = item.kind === "bug" || item.kind === "feature" ? at.issue.kinds[item.kind] : at.issue.kinds.other;
              const statusTone = STATUS_TONE[item.status] ?? STATUS_TONE.draft;
              return (
                <li key={item.id} className="border border-line bg-elev px-3.5 py-3">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="font-mono text-[11px] uppercase tracking-wide text-subtle">{kindLabel}</span>
                    <span className={`ml-auto rounded border px-1.5 py-0.5 text-[11px] font-medium ${statusTone}`}>
                      {lookup(at.issue.status, item.status)}
                    </span>
                  </div>
                  <p className="mt-1.5 text-[13.5px] font-medium leading-snug text-fg [overflow-wrap:anywhere]">
                    {item.title}
                  </p>
                  {item.reviewNote && (
                    <p className="mt-1.5 text-[12px] leading-relaxed text-muted [overflow-wrap:anywhere]">
                      <span className="font-medium text-fg">{at.issue.reviewNote}:</span> {item.reviewNote}
                    </p>
                  )}
                  <div className="mt-2.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px] text-subtle">
                    <time dateTime={item.updatedAt}>{formatDay(item.updatedAt, lang)}</time>
                    {item.githubUrl && item.githubNumber !== null && (
                      <a
                        href={item.githubUrl}
                        target="_blank"
                        rel="noopener noreferrer"
                        className="inline-flex items-center gap-1 text-accent-ink underline underline-offset-2"
                      >
                        #{item.githubNumber}
                        <ExternalLink size={11} aria-hidden />
                      </a>
                    )}
                    {item.sessionId && (
                      <button
                        type="button"
                        onClick={() => onOpenSession(item.sessionId!)}
                        className="ml-auto inline-flex items-center gap-1 text-muted transition-colors hover:text-fg"
                      >
                        <MessageSquare size={11} aria-hidden />
                        {ft.ai.openConversation}
                      </button>
                    )}
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </Panel>
  );
}

function FeedbackWorkspace({
  lang, ft, at, guard, config,
}: {
  lang: Lang;
  ft: FeedbackMessages;
  at: AssistantMessages;
  guard: Guard;
  config: AiConfig;
}) {
  const s = useAssistant(lang, guard, config, null);
  const [newChatNonce, setNewChatNonce] = useState(0);
  const [issues, setIssues] = useState<IssuesState>({ status: "loading", items: [], errorCode: null });
  const issueSeq = useRef(0);

  const loadIssues = useCallback(async () => {
    const id = ++issueSeq.current;
    setIssues((prev) => ({ ...prev, status: "loading", errorCode: null }));
    const res = await accountApi<AiIssuePage>("ai/issues?limit=20");
    if (id !== issueSeq.current) return;
    if (res.ok) setIssues({ status: "ready", items: res.data.items, errorCode: null });
    else if (!guard(res)) setIssues((prev) => ({ ...prev, status: "error", errorCode: res.code }));
  }, [guard]);

  useEffect(() => {
    void loadIssues();
    return () => {
      issueSeq.current += 1;
    };
  }, [loadIssues]);

  // 模型刚起草出问题单时，也同步刷新「我的反馈单」
  const liveIssueCount = s.live?.issues.length ?? 0;
  useEffect(() => {
    if (liveIssueCount > 0) void loadIssues();
  }, [liveIssueCount, loadIssues]);

  const upsertIssue = useCallback((updated: AiIssue) => {
    setIssues((prev) => {
      const idx = prev.items.findIndex((item) => item.id === updated.id);
      const items = idx === -1 ? [updated, ...prev.items] : prev.items.map((item) => (item.id === updated.id ? updated : item));
      return { status: "ready", items, errorCode: null };
    });
  }, []);

  const newChat = () => {
    s.select(null);
    setNewChatNonce((n) => n + 1);
  };

  const fullAssistantHref = s.selectedId
    ? `${href("/assistant", lang)}?session=${encodeURIComponent(s.selectedId)}`
    : `${href("/assistant", lang)}?kind=feedback`;

  return (
    <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_340px]">
      <Panel className="flex h-[calc(100dvh-var(--header-h)-14rem)] min-h-[520px] max-h-[680px] flex-col">
        <header className="flex flex-wrap items-center gap-2 border-b border-line px-4 py-3">
          <span aria-hidden className="grid size-7 shrink-0 place-items-center rounded-full bg-accent-soft text-accent-ink">
            <Bot size={15} />
          </span>
          <div className="min-w-0 flex-1">
            <h2 className="truncate text-[14.5px] font-semibold tracking-tight">{ft.ai.workspaceTitle}</h2>
            {s.config.dailyLimit > 0 && (
              <p className="text-[11.5px] text-subtle">{at.chat.quota(s.config.usedToday, s.config.dailyLimit)}</p>
            )}
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            <button type="button" onClick={newChat} className="btn btn-secondary btn-sm">
              <SquarePen size={13} aria-hidden />
              {ft.ai.newFeedback}
            </button>
            <a href={fullAssistantHref} className="btn btn-secondary btn-sm">
              <Maximize2 size={13} aria-hidden />
              {ft.ai.openFullPage}
            </a>
          </div>
        </header>
        <ChatArea
          lang={lang}
          t={at}
          guard={guard}
          s={s}
          compact
          defaultKind="feedback"
          lockKind
          newChatNonce={newChatNonce}
          onNewChat={newChat}
          onIssueChange={upsertIssue}
        />
      </Panel>

      <MyIssuesPanel
        lang={lang}
        ft={ft}
        at={at}
        issues={issues}
        onRefresh={() => void loadIssues()}
        onOpenSession={(sessionId) => s.select(sessionId)}
      />
    </div>
  );
}

export default function AiFeedbackPanel({ lang }: { lang: Lang }) {
  const ft = feedback[lang];
  const at = assistant[lang];
  const [phase, setPhase] = useState<Phase>(() => (hasSignedInHint() ? { kind: "loading" } : { kind: "signin" }));
  const seq = useRef(0);

  const guard = useCallback<Guard>((failure: Failure) => {
    if (failure.status === 401 && failure.code === "unauthorized") {
      setPhase({ kind: "signin" });
      return true;
    }
    if (failure.status === 403 && failure.code === "account_disabled") {
      setPhase({ kind: "disabled" });
      return true;
    }
    return false;
  }, []);

  const load = useCallback(async () => {
    const id = ++seq.current;
    setPhase({ kind: "loading" });
    const res = await accountApi<AiConfig>("ai/config");
    if (id !== seq.current) return;
    if (res.ok) setPhase({ kind: "ready", config: res.data });
    else if (!guard(res)) setPhase({ kind: "error", code: res.code });
  }, [guard]);

  useEffect(() => {
    if (phase.kind === "signin") return;
    void load();
    return () => {
      seq.current += 1;
    };
    // 仅在首次已登录时自动拉取配置
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const returnTo = `${href("/feedback", lang)}?tab=submit`;

  return (
    <div data-ai-root="">
      <FeedbackSteps ft={ft} />

      {phase.kind === "signin" && (
        <StatePanel
          icon={<LogIn size={22} />}
          title={ft.ai.signInTitle}
          desc={ft.ai.signInDesc}
          action={
            <>
              <a href={accountHref(lang, "login", returnTo)} className="btn btn-primary">
                {ft.ai.signInCta}
              </a>
              <a href={accountHref(lang, "register", returnTo)} className="btn btn-secondary">
                {ft.ai.registerCta}
              </a>
            </>
          }
        />
      )}

      {phase.kind === "loading" && (
        <div role="status" aria-label={at.loading} aria-busy="true" className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_340px]">
          <Skeleton className="h-[520px] w-full" />
          <Skeleton className="h-[420px] w-full" />
        </div>
      )}

      {phase.kind === "disabled" && <DisabledState lang={lang} />}

      {phase.kind === "error" && (
        <StatePanel
          icon={<TriangleAlert size={22} />}
          title={at.states.loadFailedTitle}
          desc={`${accountErrorText(lang, phase.code)} ${at.states.loadFailedDesc}`}
          action={
            <button type="button" onClick={() => void load()} className="btn btn-primary">
              {at.sidebar.retry}
            </button>
          }
        />
      )}

      {phase.kind === "ready" && !phase.config.available && <UnavailableState lang={lang} t={at} config={phase.config} />}

      {phase.kind === "ready" && phase.config.available && (
        <FeedbackWorkspace lang={lang} ft={ft} at={at} guard={guard} config={phase.config} />
      )}
    </div>
  );
}
