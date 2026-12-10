/** 反馈页岛：反馈追踪看板 / AI 反馈 两个标签 + 共享的 Issue 详情对话框。 */
import { useEffect, useState } from "react";
import { LayoutDashboard, Sparkles } from "lucide-react";
import type { Lang } from "@/i18n/config";
import { feedback } from "@/i18n/messages/feedback";
import ProjectBoard from "./board/ProjectBoard";
import AiFeedbackPanel from "./AiFeedbackPanel";
import IssueDialog from "./IssueDialog";
import { Tabs } from "./shared";

type Tab = "board" | "submit";

function tabFromUrl(): Tab {
  if (typeof location === "undefined") return "board";
  return new URLSearchParams(location.search).get("tab") === "submit" ? "submit" : "board";
}

export default function FeedbackApp({ lang }: { lang: Lang }) {
  const t = feedback[lang];
  const [tab, setTab] = useState<Tab>("board");
  const [issue, setIssue] = useState<number | null>(null);

  useEffect(() => {
    setTab(tabFromUrl());
    const onPop = () => setTab(tabFromUrl());
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);

  const changeTab = (next: Tab) => {
    setTab(next);
    const url = new URL(window.location.href);
    if (next === "submit") url.searchParams.set("tab", "submit");
    else url.searchParams.delete("tab");
    window.history.replaceState(null, "", url);
  };

  return (
    <>
      <div className="flex flex-wrap items-center gap-4 border-b border-line px-[clamp(20px,4vw,56px)] py-5">
        <Tabs
          label={t.tabs.label}
          idPrefix="feedback"
          active={tab}
          onChange={changeTab}
          tabs={[
            { key: "board", label: t.tabs.board, icon: LayoutDashboard },
            { key: "submit", label: t.tabs.submit, icon: Sparkles },
          ]}
        />
      </div>

      <div role="tabpanel" id={`feedback-panel-${tab}`} aria-labelledby={`feedback-tab-${tab}`}>
        {tab === "board" ? (
          <ProjectBoard lang={lang} onOpen={setIssue} />
        ) : (
          <div className="section-tight">
            <AiFeedbackPanel lang={lang} />
          </div>
        )}
      </div>

      <IssueDialog lang={lang} issueNumber={issue} onClose={() => setIssue(null)} />
    </>
  );
}
