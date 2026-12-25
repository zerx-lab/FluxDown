// 搜索词与页面条目的对应：每个条目都搜得到，每个搜索词都能定位。
import type { LayoutTreeNode } from "nsh/test";
import { expect, test } from "nsh/test";
import { openHost } from "./harness";

/** 让受其他取值控制的条目全部显示。 */
const ALL_SHOWN = {
  proxy_mode: "manual",
  default_segments: "0",
  max_auto_retries: "3",
  hash_after_download: "true",
  cdn_multi_enabled: "true",
};

/** 没有以键命名的 testID 的条目。 */
const GROUPS = [
  "domain_conn_caps",
  "category_dirs",
  "proxy_rules",
  "site_auth",
  "global_user_agent",
  "site_user_agent_rules",
  "site_request_headers",
];

interface Word {
  label: string;
  page: string;
  text: string;
  focus: string;
  note: string;
}

type Host = Awaited<ReturnType<typeof openHost>>;

async function words({ app }: Host): Promise<Word[]> {
  await app.back();
  await app.press("列出搜索词");
  await app.waitUntil(() => app.texts().some((label) => label.startsWith("categories|")));
  return app
    .texts()
    .filter((label) => label.split("|").length === 4)
    .map((label) => {
      const [page = "", text = "", focus = "", note = ""] = label.split("|");
      return { label, page, text, focus, note };
    });
}

function ids(nodes: readonly LayoutTreeNode[]): string[] {
  return nodes.flatMap((node) => {
    const key = /^(?:setting|preset)-(.+)$/.exec(node.testID ?? "")?.[1];
    return [...(key === undefined || key === "glow" ? [] : [key]), ...ids(node.children)];
  });
}

test("页面上的每个设置都有搜索词，搜索词指向的设置都在页面上", async () => {
  for (const [page, ready] of [
    ["download", "id:setting-hash_algorithm"],
    ["storage", "id:setting-default_save_dir"],
    ["network", "id:preset-cdn_max_nodes"],
    ["userAgent", "id:global-agent"],
  ] as const) {
    const host = await openHost({ page, hostId: "nas", config: ALL_SHOWN });
    await host.app.waitFor(ready);
    if (page === "network") {
      await host.app.press("id:per-protocol");
      await host.app.waitFor("id:setting-proxy_protocol_dash");
    }
    const shown = new Set([...ids(host.app.layoutTree()), ...GROUPS]);
    const known = new Set((await words(host)).filter((word) => word.page === page).map(({ focus }) => focus));
    expect({ page, unsearchable: [...shown].filter((id) => !known.has(id) && !GROUPS.includes(id)) }).toEqual({ page, unsearchable: [] });
    expect({ page, dangling: [...known].filter((id) => !shown.has(id)) }).toEqual({ page, dangling: [] });
  }
});

test("整组条目也能定位", async () => {
  const host = await openHost({ page: "download", hostId: "nas", config: ALL_SHOWN, screen: { height: 8000 } });
  const all = await words(host);
  for (const id of GROUPS) {
    const label = all.find(({ focus }) => focus === id)?.label;
    if (label === undefined) throw new Error(`${id} 没有搜索词`);
    await host.app.press(label);
    await host.app.waitFor("id:setting-glow");
    await host.app.back();
    await host.app.waitFor(label);
  }
}, 60_000);

test("条目没有显示时，说明先改哪一项并定位到那一项", async () => {
  const host = await openHost({
    page: "download",
    hostId: "nas",
    config: { default_segments: "8", max_auto_retries: "0", hash_after_download: "false", cdn_multi_enabled: "false" },
  });
  const hidden = (await words(host)).filter(({ note }) => note !== "").map(({ focus, note }) => `${focus}：${note}`);
  expect(hidden).toEqual([
    "default_segments：先把「线程数量」设为「自动」",
    "max_auto_retries：先把「失败重试次数」改为「关闭」以外的值",
    "hash_after_download：先打开「下载完成后计算文件哈希」",
    "cdn_multi_enabled：先打开「多 CDN 节点并发下载（实验性）」",
  ]);
});
