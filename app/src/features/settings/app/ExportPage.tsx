// 完成后复制：下载完成后把文件存进用户授权的文件夹，不需要「所有文件访问」权限。只管这部手机上的下载。
import type { JSX } from "nsh";
import { computed, signal, untracked } from "nsh";
import { BridgeError, type ExportItem, isCancelled, native } from "../../../bridge";
import { t } from "../../../i18n";
import { confirm, reasonOf } from "../../../shell";
import { prefs } from "../../../store";
import { Banner, Button, FileIcon, Page, Row, Section } from "../../../ui";
import { exportItems, exportStateText } from "./exports";
import { SettingItem } from "./focus";
import { lines, PrefChoice, Problem } from "./rows";

export const TREE = "mobile.export_tree";
export const TREE_LABEL = "mobile.export_tree_label";
export const MODE = "mobile.export_mode";

export const exportOn = (): boolean => prefs.get(TREE, "") !== "";

/** 要处理的排在前面。 */
const RANK: Record<ExportItem["state"], number> = { failed: 0, copying: 1, waiting: 2, done: 3 };

export function ExportPage(): JSX.Element {
  const unfinished = computed(() =>
    exportItems()
      .filter(({ state }) => state !== "done")
      .sort((a, b) => RANK[a.state] - RANK[b.state]),
  );
  const busy = signal<"pick" | "stop" | null>(null);
  const failure = signal<string | null>(null);
  /** 授权已失效：重试没有用，要重新选择文件夹。 */
  const lost = signal(false);

  const run = async (kind: "pick" | "stop", call: () => Promise<unknown>) => {
    if (untracked(busy) !== null) return;
    busy.set(kind);
    failure.set(null);
    try {
      await call();
      lost.set(false);
    } catch (error) {
      if (!isCancelled(error)) failure.set(reasonOf(error));
    } finally {
      busy.set(null);
    }
  };
  const pick = () => run("pick", () => native.export.pickTree());
  const stop = async () => {
    const left = untracked(unfinished).length;
    if (left > 0) {
      const choice = await confirm({
        title: t("appCopyStopTitle"),
        message: t("appCopyStopMessage", { n: left }),
        actions: [{ id: "stop", label: t("appCopyStop"), destructive: true }],
      });
      if (choice !== "stop") return;
    }
    await run("stop", () => native.export.clearTree());
  };

  return (
    <Page title={t("appCopyTitle")} variant="pushed">
      <If when={lost()}>
        <Banner
          tone="error"
          title={t("appCopyLost")}
          message={t("appCopyLostDetail")}
          actions={[{ label: t("appCopyRepick"), icon: "folder", busy: busy() === "pick", onPress: () => void pick() }]}
        />
      </If>
      <SettingItem id={TREE}>
        <Section footer={t("appCopyCost")}>
          <Row
            title={t("appCopyFolder")}
            icon="folder"
            value={exportOn() ? prefs.get(TREE_LABEL, "") : t("mobileNotifReadoutOff")}
            description={exportOn() ? undefined : t("appCopyFolderDetail")}
            busy={busy() === "pick"}
            error={failure()}
            onPress={() => void pick()}
            testID="export-folder"
          />
        </Section>
      </SettingItem>
      <If when={exportOn()}>
        <Mode />
      </If>
      <If when={unfinished().length > 0}>
        <Unfinished items={unfinished()} onLost={() => lost.set(true)} />
      </If>
      <If when={exportOn()}>
        <Button
          block
          variant="secondary"
          label={t("appCopyStop")}
          busy={busy() === "stop"}
          onPress={() => void stop()}
          testID="export-stop"
        />
      </If>
    </Page>
  );
}

function Mode(): JSX.Element {
  const mode = () => prefs.choice(MODE, ["copy", "move"], "copy");
  const kept = () => exportItems().filter(({ sourceKept }) => sourceKept === true).length;
  return (
    <PrefChoice
      name={MODE}
      title={t("appCopyMode")}
      description={lines(
        t(mode() === "copy" ? "appCopyCopyDetail" : "appCopyMoveDetail"),
        mode() === "move" && kept() > 0 ? t("appCopyKept", { n: kept() }) : undefined,
      )}
      options={[
        { key: "copy", label: t("webCopy") },
        { key: "move", label: t("mobileDockMove") },
      ]}
      selected={mode()}
    />
  );
}

function Unfinished(props: { items: readonly ExportItem[]; onLost: () => void }): JSX.Element {
  const failed = () => props.items.filter(({ state }) => state === "failed");
  const busy = signal(false);
  const failure = signal<string | null>(null);
  const retry = async (taskIds: readonly string[]) => {
    if (untracked(busy)) return;
    busy.set(true);
    failure.set(null);
    try {
      for (const taskId of taskIds) await native.export.retry({ taskId });
    } catch (error) {
      if (error instanceof BridgeError && error.code === "permissionDenied") props.onLost();
      else failure.set(reasonOf(error));
    } finally {
      busy.set(false);
    }
  };
  return (
    <Section
      title={t("appCopyUnfinished")}
      action={
        <If when={failed().length > 1}>
          <Button
            label={t("viewBucketRetryAll")}
            variant="ghost"
            size="sm"
            busy={busy()}
            onPress={() => void retry(untracked(failed).map(({ taskId }) => taskId))}
            testID="export-retry-all"
          />
        </If>
      }
      testID="export-unfinished"
    >
      <Problem text={failure()} />
      <Each of={props.items} key={(item) => item.taskId}>
        {(item) => (
          <Row
            title={item().name}
            titleLines={2}
            leading={<FileIcon name={item().name} />}
            description={exportStateText(item())}
            error={item().state === "failed" ? (item().text ?? t("appExportFailed")) : null}
            trailing={
              <If when={item().state === "failed"}>
                <Button
                  label={t("mobileRetry")}
                  variant="secondary"
                  size="sm"
                  disabled={busy()}
                  accessibilityHint={item().name}
                  onPress={() => void retry([untracked(item).taskId])}
                  testID={`export-retry-${item().taskId}`}
                />
              </If>
            }
            testID={`export-${item().taskId}`}
          />
        )}
      </Each>
    </Section>
  );
}
