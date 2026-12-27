// 订阅：条目流、订阅源管理、过滤规则、添加订阅源。
import { t } from "../../i18n";
import { type CommandEntry, HostScoped, offlineReason, registerCommand, registerRoute, registerSheet, registerTab, router } from "../../shell";
import { session } from "../../store";
import { watchResults } from "./actions";
import { AddSourceSheet } from "./AddSourceSheet";
import { FeedPage } from "./FeedPage";
import { startFeed, unreadTotal } from "./feed";
import { ItemSheet } from "./ItemSheet";
import { RulesPage } from "./RulesPage";
import { SourcePage } from "./SourcePage";
import { SourcesPage } from "./SourcesPage";

declare module "../../shell/routes" {
  interface Routes {
    /** 一个订阅源的过滤规则。 */
    rssRules: { sourceId: string };
  }
  interface Sheets {
    /** 一个条目的详情。 */
    rssItem: { sourceId: string; guid: string };
  }
}

export function register(): void {
  startFeed();
  watchResults();
  const addSource: CommandEntry = {
    id: "rss.add",
    title: () => t("appRssAdd"),
    icon: "plus",
    keywords: () => t("appRssAliases").split(","),
    available: () => offlineReason(session.current())?.title ?? null,
    run: () => router.present({ name: "addRssSource" }),
  };
  registerTab("rss", { page: () => <HostScoped>{() => <FeedPage />}</HostScoped>, badge: unreadTotal, create: addSource });
  registerRoute("rssSources", () => <HostScoped>{() => <SourcesPage />}</HostScoped>);
  registerRoute("rssSource", (props) => <HostScoped>{() => <SourcePage params={props.params} />}</HostScoped>);
  registerRoute("rssRules", (props) => <HostScoped>{() => <RulesPage params={props.params} />}</HostScoped>);
  registerSheet("addRssSource", AddSourceSheet, { hostScoped: true });
  registerSheet("rssItem", ItemSheet, { hostScoped: true });
  registerCommand(addSource);
  registerCommand({
    id: "rss.manage",
    title: () => t("appRssManage"),
    icon: "rss",
    keywords: () => t("appRssAliases").split(","),
    run: () => router.push({ name: "rssSources" }),
  });
}
