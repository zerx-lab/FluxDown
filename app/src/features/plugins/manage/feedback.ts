// 向插件作者反馈：问官网这个插件的仓库在哪，到它的 Issue 页提交。手机端只能发 GET（nsh.json），
// 不在应用里代发；查不到仓库、私有与开发模式的插件改去官网的通用反馈页。
import { untracked } from "nsh";
import { language, t } from "../../../i18n";
import { parseFeedbackRepository } from "../../../shared/plugins";
import type { PluginDto } from "../../../shared/protocol";
import { openOutside, toast } from "../../../shell";
import { LINKS } from "../../settings/app/links";

const generalPage = (): string => `${LINKS.site}${untracked(language).startsWith("zh") ? "/zh" : ""}/feedback`;

async function repositoryOf(identity: string): Promise<string | null> {
  try {
    const response = await fetch(`${LINKS.site}/api/feedback?pluginIdentity=${encodeURIComponent(identity)}`);
    if (response.status !== 200) return null;
    const body = (await response.json()) as { repository?: unknown } | null;
    return parseFeedbackRepository(body?.repository);
  } catch {
    return null;
  }
}

export async function openPluginFeedback(plugin: PluginDto): Promise<void> {
  const { identity, local } = untracked(() => ({ identity: plugin.identity, local: plugin.source === "private" || plugin.devMode }));
  if (local) {
    await openOutside(generalPage());
    return;
  }
  const repository = await repositoryOf(identity);
  if (repository === null) {
    toast.show({ text: t("plugFeedbackUnavailable") });
    await openOutside(generalPage());
    return;
  }
  await openOutside(`https://github.com/${repository}/issues/new`);
}
