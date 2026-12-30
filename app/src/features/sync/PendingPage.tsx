// 待处理：同步中需要先由用户决定的内容，包括其他设备同步来的，以及这台主机上的批量删除。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { type MessageKey, t, translate } from "../../i18n";
import type { SyncPendingDto } from "../../shared/protocol";
import { acceptParams, PENDING_ACTION_KEYS, type PendingAction, pendingActions } from "../../shared/sync";
import { OfflineNotice, router, toast, usePageActive } from "../../shell";
import { animateNextUpdate } from "../../theme";
import { Banner, Button, Card, EmptyState, Page, Skeleton, Text } from "../../ui";
import { createEdits, type Edits, type SyncData, useSync } from "./data";
import { named, pendingTitle } from "./labels";

const MEMBERS_LISTED = 8;

/** 能一次处理全部的两种做法；批量删除各有后果，只能逐条决定。 */
const EVERY = ["accept", "dismiss"] as const;

function submit({ host }: SyncData, item: SyncPendingDto, action: PendingAction): Promise<unknown> {
  const { sync } = host.rpc.agent;
  return action === "dismiss" ? sync.dismissPending({ id: item.id }) : sync.acceptPending(acceptParams(item, action));
}

interface DeletionText {
  title: MessageKey;
  explain: MessageKey;
  actions: Readonly<Record<"follow" | "keep" | "restore", MessageKey>>;
}

/** 批量删除的两个方向后果相反，每一处文字都分开写。 */
const DELETED_HERE: DeletionText = {
  title: "appSyncDeletedHereTitle",
  explain: "appSyncDeletedHereExplain",
  actions: { follow: "appSyncDeletedHereFollow", keep: "appSyncDeletedHereKeep", restore: "appSyncDeletedHereRestore" },
};
const DELETED_ELSEWHERE: DeletionText = {
  title: "appSyncDeletedElsewhereTitle",
  explain: "appSyncDeletedElsewhereExplain",
  actions: { follow: "appSyncDeletedElsewhereFollow", keep: "appSyncDeletedElsewhereKeep", restore: "appSyncDeletedElsewhereRestore" },
};

/** 协议约定：编号以 `:out` 结尾的是在这台主机上删的，`:in` 是在其他设备上删的。 */
const deletionOf = (item: SyncPendingDto): DeletionText => (item.id.endsWith(":out") ? DELETED_HERE : DELETED_ELSEWHERE);

function actionLabel(item: SyncPendingDto, action: PendingAction): string {
  if (action === "follow" || action === "keep" || action === "restore") return t(deletionOf(item).actions[action]);
  return translate(PENDING_ACTION_KEYS[action]);
}

export function PendingPage(): JSX.Element {
  const active = usePageActive();
  const sync = useSync();
  const { host, pending, syncing } = sync;
  pending.follow(() => active() && syncing());
  const edits = createEdits(host);
  /** 正在对全部执行的动作。 */
  const working = signal<PendingAction | null>(null);
  const items = () => named(pending.data() ?? []).shown;
  const able = (action: PendingAction) => items().filter(({ item }) => item.kind !== "bulkDelete" && pendingActions(item.kind).includes(action));
  const locked = () => host.data.readonly() || working() !== null || edits.pending();

  const act = async (item: SyncPendingDto, action: PendingAction): Promise<boolean> => {
    const ok = await edits.run(item.id, () => submit(sync, item, action));
    if (ok && !edits.gone()) animateNextUpdate();
    return ok;
  };
  const every = async (action: PendingAction) => {
    const targets = able(action).map(({ item }) => item);
    working.set(action);
    let failed = 0;
    for (const item of targets) if (!(await act(item, action))) failed += 1;
    working.set(null);
    await pending.reload();
    if (failed > 0) {
      const text = edits.gone() ? t("appSyncEveryLeft", { host: host.name(), n: failed }) : t("appSyncEveryFailed", { n: failed });
      toast.show({ tone: "error", text });
    } else if (!edits.gone()) Haptics.notification("success");
  };

  return (
    <Page title={t("syncPendingTitle")} variant="pushed">
      <OfflineNotice />
      <If when={pending.error()}>
        {(error) => (
          <Banner
            tone="error"
            title={t("appSyncPendingFailed")}
            message={error()}
            actions={[{ label: t("mobileRetry"), disabled: host.data.readonly(), onPress: () => void pending.reload() }]}
          />
        )}
      </If>
      <If when={pending.data() === null && pending.error() === null && syncing()}>
        <Skeleton height={160} />
      </If>
      <If when={items().length === 0 && (pending.data() !== null || !syncing())}>
        <EmptyState icon="circle-check" title={t("appSyncPendingEmpty")} message={t("appSyncPendingEmptyMessage")} />
      </If>
      <If when={working() !== null || able("dismiss").length > 1}>
        <View class="flex-row flex-wrap gap-3">
          {/* 执行中条目越来越少，正在执行的按钮要留到做完。 */}
          <Each of={EVERY.filter((action) => working() === action || able(action).length > 1)} key={(action) => action}>
            {(action) => (
              <Button
                variant="secondary"
                label={t(action() === "accept" ? "appSyncAcceptAll" : "appSyncDismissAll", { n: able(action()).length })}
                busy={working() === action()}
                disabled={locked()}
                onPress={() => void every(action())}
                testID={`sync-every-${action()}`}
              />
            )}
          </Each>
        </View>
      </If>
      <Each of={items()} key={({ item }) => item.id}>
        {(entry) => <PendingCard item={entry().item} name={entry().name} edits={edits} locked={locked()} onAction={act} />}
      </Each>
    </Page>
  );
}

interface PendingCardProps {
  item: SyncPendingDto;
  name: string;
  edits: Edits;
  locked: boolean;
  onAction: (item: SyncPendingDto, action: PendingAction) => Promise<boolean>;
}

const EXPLAINS: Readonly<Record<Exclude<SyncPendingDto["kind"], "bulkDelete">, MessageKey>> = {
  credentials: "appSyncExplainCredentials",
  incoming: "appSyncExplainIncoming",
  consent: "appSyncExplainUnsupported",
  needsPlugin: "appSyncExplainUnsupported",
};

function PendingCard(props: PendingCardProps): JSX.Element {
  const { host } = useSync();
  const running = signal<PendingAction | null>(null);
  const members = () => props.item.members ?? [];
  const heading = () => {
    const kind = pendingTitle(props.item.kind);
    return props.item.sourceDevice ? `${kind} · ${t("syncPendingFrom", { device: props.item.sourceDevice })}` : kind;
  };
  const title = () =>
    props.item.kind === "bulkDelete" ? t(deletionOf(props.item).title, { name: props.name, n: members().length }) : props.name;
  const explain = () => {
    const { kind } = props.item;
    return kind === "bulkDelete" ? t(deletionOf(props.item).explain, { host: host.name() }) : t(EXPLAINS[kind]);
  };
  const press = async (action: PendingAction) => {
    if (action === "fill") {
      router.present({ name: "syncFill", item: props.item });
      return;
    }
    running.set(action);
    await props.onAction(props.item, action);
    running.set(null);
  };
  return (
    <Card padding="md" testID={`sync-pending-${props.item.id}`}>
      <View class="gap-1">
        <Text variant="meta" tone="muted">
          {heading()}
        </Text>
        <Text weight="strong" lines={3}>
          {title()}
        </Text>
        <Text variant="meta">{explain()}</Text>
        <If when={members().length > 0}>
          <Text variant="meta" tone="muted">
            {members().slice(0, MEMBERS_LISTED).join("\n")}
          </Text>
        </If>
        <If when={members().length > MEMBERS_LISTED}>
          <Text variant="meta" tone="muted">
            {t("appSyncOthers", { n: members().length - MEMBERS_LISTED })}
          </Text>
        </If>
        <If when={props.edits.error(props.item.id)}>
          {(error) => (
            <Text variant="meta" tone="destructive" selectable>
              {error()}
            </Text>
          )}
        </If>
      </View>
      <View class="flex-row flex-wrap gap-2">
        <Each of={pendingActions(props.item.kind)} key={(action) => action}>
          {(action, index) => (
            <Button
              size="sm"
              variant={action() === "follow" ? "destructive" : index() === 0 && action() !== "dismiss" ? "primary" : "secondary"}
              label={actionLabel(props.item, action())}
              busy={running() === action()}
              disabled={props.locked}
              onPress={() => void press(action())}
              testID={`sync-${action()}`}
            />
          )}
        </Each>
      </View>
    </Card>
  );
}
