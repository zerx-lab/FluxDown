// 订阅测试的公共部分：能应答 `daemon.rss.*` 的假主机，改动经事件推回界面。
import { createFakeHost, type FakeHost } from "../../../bridge/fake/host";
import { sampleRssSource } from "../../../bridge/fake/rssSamples";
import { sampleTask } from "../../../bridge/fake/samples";
import type { PluginDto, RssItemActionParams, RssItemDto, RssSourceDto, RssSourceIdParams } from "../../../shared/protocol";
import { RSS_ITEM_STATUS } from "../../../shared/protocol";
import { openFixture, type ScreenOptions, type Shell } from "../../../shell/__tests__/harness";

export const NOW = Math.floor(Date.now() / 1000);

export const source = (sourceId: string, patch: Partial<RssSourceDto> = {}): RssSourceDto => ({
  ...sampleRssSource(NOW * 1000),
  sourceId,
  name: `源 ${sourceId}`,
  url: `https://${sourceId}.example/feed`,
  excludePattern: "",
  unreadCount: 0,
  ...patch,
});

export const item = (sourceId: string, guid: string, patch: Partial<RssItemDto> = {}): RssItemDto => ({
  sourceId,
  guid,
  title: `条目 ${guid}`,
  link: "",
  enclosureUrl: `https://${sourceId}.example/${guid}.iso`,
  enclosureLength: 1024 * 1024,
  pubDate: NOW - 600,
  fetchedAt: NOW - 300,
  status: RSS_ITEM_STATUS.new,
  taskId: "",
  episodeKey: "",
  reason: "",
  ...patch,
});

export interface Opened extends Shell {
  /** 主机收到新条目。 */
  arrive(added: RssItemDto): void;
  sources(): readonly RssSourceDto[];
}

export interface OpenOptions {
  sources: readonly RssSourceDto[];
  items: readonly RssItemDto[];
  plugins?: readonly PluginDto[];
  before?: (fake: FakeHost) => void;
  screen?: ScreenOptions;
}

export async function openRss(options: OpenOptions): Promise<Opened> {
  const fake = createFakeHost();
  const core = fake.core();
  let items = [...options.items];
  const pending = (sourceId: string) => items.filter((row) => row.sourceId === sourceId && row.status === RSS_ITEM_STATUS.new).length;
  const counted = (list: readonly RssSourceDto[]) => list.map((row) => ({ ...row, unreadCount: pending(row.sourceId) }));
  const publish = (list: readonly RssSourceDto[]) => core.daemon({ type: "engine", data: { type: "rssSourcesChanged", sources: counted(list) } });
  const announce = (sourceId: string) =>
    core.daemon({ type: "engine", data: { type: "rssItemsChanged", sourceId, items: items.filter((row) => row.sourceId === sourceId), notifyTitles: [] } });
  const change = (sourceId: string, next: (row: RssItemDto) => RssItemDto) => {
    items = items.map((row) => (row.sourceId === sourceId ? next(row) : row));
    announce(sourceId);
    publish(core.snapshot.daemon.rssSources);
  };
  core.replace({ ...core.snapshot, daemon: { ...core.snapshot.daemon, rssSources: counted(options.sources), rssItemRevisions: {}, plugins: [...(options.plugins ?? [])] } });

  const ok = { ok: true };
  // 与主机一样按 `offset` 分页，每页最多 500 条。
  core.respond("daemon.rss.getItems", (params) => {
    const { sourceId, offset } = params as RssSourceIdParams & { offset: number };
    return items.filter((row) => row.sourceId === sourceId).slice(offset, offset + 500);
  });
  core.respond("daemon.rss.itemAction", (params) => {
    const request = params as RssItemActionParams;
    const { sourceId } = request;
    if (request.action === "readAll") {
      change(sourceId, (row) => (row.status === RSS_ITEM_STATUS.new ? { ...row, status: RSS_ITEM_STATUS.ignored } : row));
    } else if (request.action === "ignore") {
      change(sourceId, (row) => (row.guid === request.guid ? { ...row, status: RSS_ITEM_STATUS.ignored } : row));
    } else {
      for (const guid of request.guids) {
        const taskId = `rss-${guid}`;
        core.daemon({ type: "taskChanged", data: sampleTask({ taskId, fileName: `${guid}.iso`, status: 0 }) });
        change(sourceId, (row) => (row.guid === guid ? { ...row, status: RSS_ITEM_STATUS.downloaded, taskId } : row));
      }
      return { ok: true, done: request.guids.length, failed: 0 };
    }
    return ok;
  });
  core.respond("daemon.rss.updateSource", (params) => {
    const input = params as RssSourceDto;
    publish(core.snapshot.daemon.rssSources.map((row) => (row.sourceId === input.sourceId ? { ...row, ...input } : row)));
    return ok;
  });
  core.respond("daemon.rss.createSource", (params) => {
    publish([...core.snapshot.daemon.rssSources, source("new", params as Partial<RssSourceDto>)]);
    return { sourceId: "new" };
  });
  core.respond("daemon.rss.deleteSource", (params) => {
    publish(core.snapshot.daemon.rssSources.filter((row) => row.sourceId !== (params as RssSourceIdParams).sourceId));
    return ok;
  });
  core.respond("daemon.rss.refreshSource", () => ok);
  options.before?.(fake);

  const shell = await openFixture(fake, "./fixtures/rss.tsx", { height: 2400, ...options.screen });
  return {
    ...shell,
    arrive(added) {
      items = [added, ...items];
      const at = added.fetchedAt;
      announce(added.sourceId);
      publish(core.snapshot.daemon.rssSources.map((row) => (row.sourceId === added.sourceId ? { ...row, lastFetchAt: at, lastSuccessAt: at } : row)));
    },
    sources: () => core.snapshot.daemon.rssSources,
  };
}
