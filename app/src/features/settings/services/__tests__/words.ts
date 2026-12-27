// 搜索词测试的公共部分：列出登记的搜索词，与页面上的条目核对。
import type { LayoutTreeNode } from "nsh/test";
import type { Shell } from "../../../../shell/__tests__/harness";

export interface Word {
  label: string;
  page: string;
  focus: string;
  note: string;
}

/** 从设置页回到入口，列出全部搜索词。 */
export async function words({ app }: Pick<Shell, "app">): Promise<Word[]> {
  await app.back();
  await app.press("列出搜索词");
  const labels = () => app.texts().filter((label) => label.split("|").length === 4);
  await app.waitUntil(() => labels().length > 0);
  return labels().map((label) => {
    const [page = "", , focus = "", note = ""] = label.split("|");
    return { label, page, focus, note };
  });
}

/** 页面上设置条目的键。 */
export function settingIds(nodes: readonly LayoutTreeNode[]): string[] {
  return nodes.flatMap((node) => {
    const key = /^(?:setting|preset)-(.+)$/.exec(node.testID ?? "")?.[1];
    return [...(key === undefined || key === "glow" ? [] : [key]), ...settingIds(node.children)];
  });
}
