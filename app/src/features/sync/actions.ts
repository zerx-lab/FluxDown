// 会改动同步范围的动作。含凭据的内容上云之前、以及凭据还留在云端就要停止同步之前，都先问清楚。
// 主机在调用时就已定下（`sync.host`）：确认框开着时换了主机，请求也不会落到别的主机上。
import { untracked } from "nsh";
import { t } from "../../i18n";
import type { SyncCollectionPolicyDto, SyncScopeDto, SyncScopeItemDto } from "../../shared/protocol";
import { collectionPolicy, collectionScopeOf, findScopeItem, groupToggleRequest, RSS_SOURCES_SCOPE, WEBHOOK_ENDPOINTS_SCOPE } from "../../shared/sync";
import { confirm, router } from "../../shell";
import type { Edits, SyncData } from "./data";
import { itemName, listed } from "./labels";

const sharesCredentials = (item: SyncScopeItemDto) => item.kind === "collection" && collectionPolicy(item).syncCredentials;

/** `item` 的凭据随哪个集合上传：它自己，或它所在的集合；不上传时为 null。 */
export function credentialSource(tree: SyncScopeDto | null, item: SyncScopeItemDto): SyncScopeItemDto | null {
  const parent = collectionScopeOf(item.key);
  const source = parent === null ? item : findScopeItem(tree, parent);
  return source !== undefined && sharesCredentials(source) ? source : null;
}

/** 上传凭据前必须看到的后果；恢复同步的面板里也用它。没有列出的内容不写名称。 */
export function credentialsRisk(collection: string, host: string): string {
  switch (collection) {
    case RSS_SOURCES_SCOPE:
      return t("appSyncCredentialsRss", { host });
    case WEBHOOK_ENDPOINTS_SCOPE:
      return t("appSyncCredentialsWebhooks", { host });
    default:
      return t("appSyncCredentialsOther", { host });
  }
}

const unique = (texts: readonly string[]) => [...new Set(texts)];

/** 主机答应清除后，要再完成一次同步云端才真的清掉。 */
const clearingUnfinished = (sync: SyncData) =>
  sync.clearedAt !== undefined && (untracked(sync.status).lastSyncedAtUnixMs ?? null) === sync.clearedAt;

async function savePolicy(sync: SyncData, collection: string, policy: SyncCollectionPolicyDto, clears: boolean): Promise<void> {
  const status = await sync.host.rpc.agent.sync.setCollectionPolicy({ collection, policy });
  if (clears) sync.clearedAt = status.lastSyncedAtUnixMs ?? null;
}

/** 先让主机清掉云端的凭据并推送完成，再停止同步：停止后就不会再推送，云端副本会一直留着。 */
async function clearCredentials(sync: SyncData, items: readonly SyncScopeItemDto[]): Promise<void> {
  for (const item of items) await savePolicy(sync, item.key, { ...collectionPolicy(item), syncCredentials: false }, true);
  await sync.host.rpc.agent.sync.now();
  sync.clearedAt = undefined;
}

/** 停止同步；`holding` 的凭据还在云端、或上次清除还没完成（`unfinished`）时先问要不要清除。`stop` 是真正停止的请求。 */
async function stopSync(
  sync: SyncData,
  edits: Edits,
  row: string,
  holding: readonly SyncScopeItemDto[],
  stop: () => Promise<unknown>,
  unfinished = false,
): Promise<void> {
  let choice: "clear" | "keep" | null = "keep";
  if (holding.length > 0 || unfinished) {
    const names = unique(holding.map((item) => (listed(item.key) ? itemName(item) : t("appSyncUnlisted"))));
    choice = await confirm({
      title: t("appSyncLeaveTitle"),
      message: [t("appSyncLeaveMessage", { host: sync.host.name() }), names.join("\n")].filter(Boolean).join("\n\n"),
      actions: [
        { id: "clear", label: t("appSyncLeaveClear") },
        { id: "keep", label: t("appSyncLeaveKeep"), destructive: true },
      ],
    });
  }
  if (choice === null) return;
  await edits.set(
    row,
    false,
    async () => {
      if (choice === "clear") await clearCredentials(sync, holding);
      await stop();
    },
    sync.scope.reload,
  );
}

/** 总开关。影响主机上的全部同步内容，所以没有列出的集合带着凭据时也要问。 */
export async function toggleSync(sync: SyncData, edits: Edits, next: boolean): Promise<void> {
  const rpc = sync.host.rpc.agent.sync;
  // 哪些集合带着凭据以主机此刻的选择为准，读不到就不往下做。
  let sharing: SyncScopeItemDto[] = [];
  const known = await edits.run("enabled", async () => {
    sharing = (await rpc.scope()).groups.flatMap((group) => group.items).filter(sharesCredentials);
  });
  if (!known) return;
  if (!next) {
    await stopSync(sync, edits, "enabled", sharing, () => rpc.disable(), clearingUnfinished(sync));
    return;
  }
  // 上次开着凭据同步就关掉了总开关：重新开启会立即上传，要再确认一次。
  // 整组已关、个别成员仍在同步时也会上传；同步关闭期间主机不一定列得出成员，所以不看组的开关。
  if (sharing.length > 0) {
    const host = sync.host.name();
    const agreed = await confirm({
      title: t("syncCredentialsConfirmTitle"),
      message: unique(sharing.map((item) => credentialsRisk(item.key, host))).join("\n\n"),
      actions: [{ id: "go", label: t("syncCredentialsConfirmAction") }],
    });
    if (agreed === null) return;
  }
  await edits.set("enabled", true, () => rpc.enable());
}

/** 一组或一项的开关。停止同步立即执行；恢复同步要先选以哪边为准，由面板提交。 */
export async function toggleItems(sync: SyncData, edits: Edits, row: string, items: readonly SyncScopeItemDto[]): Promise<void> {
  const request = groupToggleRequest(items);
  if (request === null) return;
  if (!request.localOnly) {
    router.present({ name: "syncPrefer", keys: request.keys });
    return;
  }
  const stop = () => sync.host.rpc.agent.sync.setLocalOnly({ keys: request.keys, localOnly: true });
  const tree = untracked(sync.scope.data);
  const member = items.find((item) => item.kind === "member" && credentialSource(tree, item) !== null);
  if (member === undefined) {
    await stopSync(sync, edits, row, items.filter((item) => item.synced && sharesCredentials(item)), stop);
    return;
  }
  // 凭据按整个集合清除，单独停用一条时清不掉它的那一份。
  const agreed = await confirm({
    title: t("appSyncMemberLeaveTitle", { name: itemName(member) }),
    message: t("appSyncMemberLeaveMessage", { host: sync.host.name(), toggle: t("syncPolicyCredentials") }),
    actions: [{ id: "go", label: t("appSyncMemberLeaveAction") }],
  });
  if (agreed !== null) await edits.set(row, false, stop, sync.scope.reload);
}

export type PolicyRow = "incoming" | "deletes" | "rssAutoDownload" | "syncCredentials";

export const policyRowId = (item: SyncScopeItemDto, row: PolicyRow): string => `${item.key}:${row}`;

/** 行上显示的开关值：「先询问」「保留本机」是打开。 */
export function policyValue(edits: Edits, item: SyncScopeItemDto, row: PolicyRow): boolean {
  const policy = collectionPolicy(item);
  const actual = {
    incoming: policy.incoming === "ask",
    deletes: policy.deletes === "keep",
    rssAutoDownload: policy.rssAutoDownload,
    syncCredentials: policy.syncCredentials,
  }[row];
  return edits.value(policyRowId(item, row), actual);
}

/** 主机按整份策略保存，所以带上其余几项此刻显示的值。 */
export async function setPolicy(sync: SyncData, edits: Edits, item: SyncScopeItemDto, row: PolicyRow, next: boolean): Promise<void> {
  if (row === "syncCredentials") {
    const agreed = await confirm({
      title: t(next ? "syncCredentialsConfirmTitle" : "appSyncCredentialsStopTitle"),
      message: next ? credentialsRisk(item.key, sync.host.name()) : t("appSyncCredentialsStopMessage"),
      actions: [{ id: "go", label: t(next ? "syncCredentialsConfirmAction" : "appSyncCredentialsStopAction") }],
    });
    if (agreed === null) return;
  }
  const policy = untracked((): SyncCollectionPolicyDto => {
    const shown = (name: PolicyRow) => (name === row ? next : policyValue(edits, item, name));
    return {
      incoming: shown("incoming") ? "ask" : "auto",
      deletes: shown("deletes") ? "keep" : "follow",
      rssAutoDownload: shown("rssAutoDownload"),
      syncCredentials: shown("syncCredentials"),
    };
  });
  await edits.set(
    policyRowId(item, row),
    next,
    () => savePolicy(sync, item.key, policy, row === "syncCredentials" && !next),
    sync.scope.reload,
  );
}
