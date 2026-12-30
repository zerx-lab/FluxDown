// 恢复同步前选择以哪边为准：全部用云端、全部用本机，或逐项选择。主机不提供两边的值，
// 能给出的差别是云端那份由哪台设备、在什么时候改的。
import type { JSX } from "nsh";
import { computed, signal, untracked, View } from "nsh";
import { fmt, t } from "../../i18n";
import type { SyncPrefer, SyncScopeItemDto } from "../../shared/protocol";
import { findScopeItem } from "../../shared/sync";
import { OfflineNotice, type SheetControl, type Sheets } from "../../shell";
import { animateNextUpdate } from "../../theme";
import { Banner, Button, Card, Row, Segmented, type SegmentedOption, Sheet, Text } from "../../ui";
import { credentialSource, credentialsRisk } from "./actions";
import { createEdits, useSync } from "./data";
import { itemName } from "./labels";

type Choice = SyncPrefer | "each";

export function PreferSheet(props: { params: Sheets["syncPrefer"]; sheet: SheetControl }): JSX.Element {
  const { host, scope } = useSync();
  const edits = createEdits(host, { open: () => props.sheet.open });
  const choice = signal<Choice>("cloud");
  const picked = signal<Readonly<Record<string, SyncPrefer>>>({});
  /** 前一半已经成功、后一半失败时，重试只发剩下的。 */
  const done = signal<ReadonlySet<string>>(new Set());

  // 提交后范围会刷新，面板关闭前仍列出原来的项。
  const items = untracked(() =>
    props.params.keys.map((key) => findScopeItem(scope.data(), key)).filter((item): item is SyncScopeItemDto => item !== undefined),
  );
  const names = items.map((item) => itemName(item));
  const risky = untracked(() => items.map((item) => credentialSource(scope.data(), item)).find((source) => source !== null));

  const sides = (): SegmentedOption<SyncPrefer>[] => [
    { key: "cloud", label: t("syncPreferCloud"), icon: "cloud" },
    { key: "local", label: t("syncPreferLocal"), icon: "smartphone" },
  ];
  const options = (): SegmentedOption<Choice>[] =>
    items.length > 1 ? [...sides(), { key: "each", label: t("appSyncPreferEach"), icon: "list-checks" }] : sides();
  const sideOf = (key: string): SyncPrefer => {
    const chosen = choice();
    return chosen === "each" ? (picked()[key] ?? "cloud") : chosen;
  };
  const explain = computed(() => {
    if (choice() === "each") return t("appSyncPreferEachHint");
    return choice() === "cloud" ? t("appSyncPreferCloudHint", { host: host.name() }) : t("appSyncPreferLocalHint", { host: host.name() });
  });

  const submit = async () => {
    const ok = await edits.run("submit", async () => {
      for (const prefer of ["cloud", "local"] as const) {
        const keys = untracked(() => items.map(({ key }) => key).filter((key) => sideOf(key) === prefer && !done().has(key)));
        if (keys.length === 0) continue;
        await host.rpc.agent.sync.setLocalOnly({ keys, localOnly: false, prefer });
        done.update((all) => new Set([...all, ...keys]));
      }
    });
    await scope.reload();
    if (ok) props.sheet.onClose();
  };

  return (
    <Sheet
      {...props.sheet}
      title={items.length === 1 ? t("appSyncPreferOne", { name: names[0] ?? "" }) : t("appSyncPreferMany", { n: items.length })}
      description={t("appSyncPreferDesc")}
      footer={
        <Button
          block
          label={t(risky === undefined ? "appSyncPreferStart" : "syncCredentialsConfirmAction")}
          busy={edits.busy("submit")}
          disabled={host.data.readonly() || items.length === 0}
          onPress={() => void submit()}
          testID="sync-prefer-submit"
        />
      }
      testID="sync-prefer"
    >
      <OfflineNotice />
      <Segmented
        options={options()}
        selected={choice()}
        onSelect={(next) => {
          animateNextUpdate();
          choice.set(next);
        }}
        accessibilityLabel={t("syncPreferTitle")}
        disabled={edits.busy("submit")}
      />
      <Text variant="meta" tone="muted">
        {explain()}
      </Text>
      <If when={risky}>{(item) => <Banner tone="warning" title={t("syncCredentialsConfirmTitle")} message={credentialsRisk(item().key, host.name())} />}</If>
      <Card>
        <Each of={items} key={(item) => item.key}>
          {(item, index) => (
            <View>
              <Row title={names[index()] ?? ""} description={cloudCopy(item())} separator={index() > 0} />
              <If when={choice() === "each"}>
                <View class="px-4 pb-3">
                  <Segmented
                    options={sides()}
                    selected={sideOf(item().key)}
                    onSelect={(side) => picked.update((all) => ({ ...all, [item().key]: side }))}
                    accessibilityLabel={names[index()] ?? ""}
                    disabled={edits.busy("submit") || done().has(item().key)}
                  />
                </View>
              </If>
            </View>
          )}
        </Each>
      </Card>
      <If when={edits.error("submit")}>
        {(error) => <Banner tone="error" title={t("appSyncPreferFailed")} message={error()} />}
      </If>
    </Sheet>
  );
}

function cloudCopy(item: SyncScopeItemDto): string | undefined {
  if (!item.lastDevice && !item.editedAtUnixMs) return undefined;
  const from = item.lastDevice ? t("syncPendingFrom", { device: item.lastDevice }) : "";
  const at = item.editedAtUnixMs ? fmt.relative(item.editedAtUnixMs / 1000) : "";
  return t("appSyncCloudCopy", { detail: [from, at].filter(Boolean).join(" · ") });
}
