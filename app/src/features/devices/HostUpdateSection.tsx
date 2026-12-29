// 主机页的「版本与更新」：检查、确认、下载、安装、重启，直到主机回来。
import type { JSX } from "nsh";
import { computed, signal, untracked, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import { confirmHostUpdate, usePageState } from "../../shell";
import { type HostEntry, hostUpdate } from "../../store";
import { Banner, Button, Disclosure, Divider, ProgressLine, Row, Section, Text } from "../../ui";
import { hostInfo } from "./info";
import type { HostLink } from "./link";
import { ReleaseNotes } from "./ReleaseNotes";
import { runUpdate } from "./updateRuns";
import { mismatchView, type UpdateNote, type UpdateProgress, type UpdateView, updateView } from "./updateView";

export function HostUpdateSection(props: { host: HostEntry; link: HostLink }): JSX.Element {
  const hostId = () => props.host.id;
  const checking = signal(false);
  const checkError = signal<unknown>(null);
  const cancelFailed = signal(false);
  const notesOpen = usePageState("hostUpdateNotes", () => false);
  /** 实时的更新状态；没连着时为 null。 */
  const status = () => {
    const data = props.link.data();
    return data === null || data.readonly() ? null : (data.agentField("update") ?? null);
  };

  const check = async () => {
    const rpc = untracked(() => props.link.rpc());
    if (rpc === null || untracked(checking)) return;
    checkError.set(null);
    checking.set(true);
    try {
      // 不带渠道：用主机自己设定的渠道。
      await rpc.agent.update.check();
    } catch (error) {
      Haptics.notification("error");
      checkError.set(error);
    } finally {
      checking.set(false);
    }
  };
  const install = async () => {
    const hello = untracked(() => props.link.data()?.hello());
    const current = untracked(status);
    if (!hello || current === null) return;
    const id = untracked(hostId);
    cancelFailed.set(false);
    if (await confirmHostUpdate(id, current.currentVersion, current.latestVersion)) await runUpdate(id, hello);
  };
  const cancel = async () => {
    cancelFailed.set(false);
    try {
      await untracked(() => props.link.rpc())?.agent.update.cancel();
    } catch {
      Haptics.notification("error");
      cancelFailed.set(true);
    }
  };

  const view = computed((): UpdateView => {
    const mismatched = hostUpdate.of(hostId());
    if (mismatched !== null) return mismatchView(hostId(), mismatched);
    return updateView(hostId(), status(), {
      check: () => void check(),
      install: () => void install(),
      cancel: () => void cancel(),
      checking: checking(),
      checkError: checkError(),
      cancelFailed: cancelFailed(),
    });
  });
  const version = () => hostInfo(hostId())?.version;
  const notes = () => {
    const found = hostUpdate.of(hostId())?.status ?? status();
    return found?.hasUpdate ? found.notes : [];
  };
  /** 正忙、或横幅里已经有「重试」时不重复给出。 */
  const checkable = () => status() !== null && view().banner === undefined && view().note?.busy !== true && view().progress === undefined;

  return (
    <If when={version() !== undefined || Object.keys(view()).length > 0}>
      <View class="gap-3" testID="host-update">
        <If when={view().banner}>{(banner) => <Banner {...banner()} />}</If>
        <Section
          title={t("appHostVersionSection")}
          action={
            checkable() ? (
              <Button variant="ghost" size="sm" label={t("checkUpdate")} onPress={() => void check()} testID="host-update-check" />
            ) : undefined
          }
        >
          <If when={version()}>{(current) => <Row title={t("currentVersion")} value={`v${current()}`} />}</If>
          <If when={view().progress}>{(progress) => <Progress progress={progress()} />}</If>
          <If when={view().note}>{(note) => <Note note={note()} />}</If>
          <If when={notes().length > 0}>
            <Divider inset={16} />
            <View class="px-4">
              <Disclosure title={t("mobileUpdateNotesTitle")} open={notesOpen()} onOpenChange={(open) => notesOpen.set(open)} testID="host-update-notes">
                <ReleaseNotes notes={notes()} />
              </Disclosure>
            </View>
          </If>
        </Section>
      </View>
    </If>
  );
}

function Progress(props: { progress: UpdateProgress }): JSX.Element {
  return (
    <>
      <Divider inset={16} />
      <View class="gap-2 px-4 py-3" testID="host-update-progress">
        <Text weight="medium">{props.progress.title}</Text>
        <ProgressLine value={props.progress.value} accessibilityLabel={props.progress.title} />
        <If when={props.progress.detail}>
          {(detail) => (
            <Text variant="meta" tone="muted" numeric>
              {detail()}
            </Text>
          )}
        </If>
        <If when={props.progress.error}>
          {(error) => (
            <Text variant="meta" tone="destructive">
              {error()}
            </Text>
          )}
        </If>
        <If when={props.progress.actions}>
          {(actions) => (
            <View class="-ml-3 flex-row flex-wrap gap-1">
              <Each of={actions()} key={(action) => action.label}>
                {(action) => (
                  <Button variant="ghost" size="sm" icon={action().icon} label={action().label} onPress={() => action().onPress()} />
                )}
              </Each>
            </View>
          )}
        </If>
      </View>
    </>
  );
}

function Note(props: { note: UpdateNote }): JSX.Element {
  return (
    <>
      <Row title={props.note.title} description={props.note.description} busy={props.note.busy} />
      <Each of={props.note.actions ?? []} key={(action) => action.label}>
        {(action) => (
          <View class="px-4 pb-4">
            <Button
              block
              variant="secondary"
              icon={action().icon}
              label={action().label}
              onPress={() => action().onPress()}
              testID="host-update-action"
            />
          </View>
        )}
      </Each>
    </>
  );
}
