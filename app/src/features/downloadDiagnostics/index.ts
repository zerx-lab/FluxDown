import { t } from "../../i18n";
import { CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS } from "../../shared/protocol";
import { registerRoute, registerTaskAction, router } from "../../shell";
import { session } from "../../store";
import { DiagnosticsPage } from "./DiagnosticsPage";
import { diagnosableTask } from "./scope";

export function register(): void {
  registerRoute("downloadDiagnostics", DiagnosticsPage);
  registerTaskAction({
    id: "downloadDiagnostics",
    section: "edit",
    order: 90,
    places: { list: "menu", detail: "menu" },
    icon: () => "activity",
    label: () => t("webDiagDiagnose"),
    state: (tasks) => tasks.length !== 1 || !diagnosableTask(tasks[0]!) || session.hello()?.capabilities.includes(CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS) !== true
      ? "hidden" : session.phase() === "ready" ? "ready" : { reason: t("appActionOffline") },
    run: async ([task]) => {
      if (task) router.push({ name: "downloadDiagnostics", hostId: session.hostId(), taskId: task.taskId, createdAt: task.createdAt });
      return false;
    },
  });
}
