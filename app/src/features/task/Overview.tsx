// 概况：头部的卡片、失败原因、随手能调的几项、保存位置与标签、链接、校验、速度记录、时间与编号。
// 随进度变化的数值都在头部，下面不重复。
import type { JSX } from "nsh";
import { computed, View } from "nsh";
import { LOCAL_HOST_ID } from "../../bridge";
import { fmt, t } from "../../i18n";
import { copyableShareUrl, isReplaceableUrl, parseTimestampSecs, sourcePageUrl } from "../../shared/downloads";
import { TASK_STATUS, type TaskSpeedHistoryDto } from "../../shared/protocol";
import { folderName, FolderSheet, isAppFolder, openPage, pageIcon, router, usePageHost } from "../../shell";
import { Row, Section, Stats } from "../../ui";
import { exportItems, exportStateText } from "../settings/app/exports";
import { LinkEditor, TagsEditor } from "./editors";
import { FailureBanner } from "./FailureBanner";
import { explainFailure } from "./failure";
import { FieldRow, SettingsFailure } from "./fields";
import { HashCheck } from "./HashCheck";
import { Hero } from "./Hero";
import { linkShown } from "./name";
import { Category, Options } from "./Options";
import { isOpenRecording, shorten } from "./rules";
import { type TaskFacts, useTaskFacts, useTaskScope } from "./scope";
import { RecordCurve } from "./SpeedCurve";
import { useFolderChange } from "./useFolderChange";
import { recordStats, useSpeedHistory } from "./useSpeed";

const finished = (facts: TaskFacts): boolean => facts.status === TASK_STATUS.completed;

/** 旧主机不提供限速、分类、标签这些属性，也不能改保存目录；没存好的录制同样不能改。 */
const editableHost = (facts: TaskFacts): boolean => facts.properties !== undefined && !isOpenRecording(facts);

export function Overview(props: { taskId: string }): JSX.Element {
  const facts = useTaskFacts(() => props.taskId);
  const running = computed(() => facts()?.status === TASK_STATUS.downloading);
  const record = useSpeedHistory(() => props.taskId, running);
  return (
    <If when={facts()}>
      {(current) => (
        <View class="gap-6 self-stretch">
          <Hero taskId={props.taskId} record={record()} />
          <FailureBanner taskId={props.taskId} />
          <If when={editableHost(current())}>
            <SettingsFailure />
          </If>
          <If when={!finished(current())}>
            <Options facts={current()} />
          </If>
          <Place facts={current()} />
          <Links facts={current()} />
          <If when={finished(current()) && !current().isDirectory && !current().fileMissing} else={<PendingChecksum facts={current()} />}>
            <HashCheck facts={current()} />
          </If>
          {/* 已完成的任务写在头部。 */}
          <If when={finished(current()) ? null : record()}>
            {(shown) => <SpeedRecord record={shown()} curve={current().status === TASK_STATUS.error} />}
          </If>
          <Records facts={current()} />
        </View>
      )}
    </If>
  );
}

function Place(props: { facts: TaskFacts }): JSX.Element {
  const host = usePageHost();
  const { editable, slot } = useTaskScope();
  const folder = useFolderChange(() => props.facts.taskId);
  const loading = () => editable.snapshot() === null;
  const movable = () =>
    editableHost(props.facts) && !props.facts.fileMissing && editable.snapshot()?.capabilities.storage !== false;
  const tags = () => props.facts.properties?.tags ?? [];
  // 目录在哪台机器上：不是这部手机时写出它的名字。
  const where = () => (host.hostId === LOCAL_HOST_ID ? undefined : t("appTaskOn", { host: host.name() }));

  const locked = () => !props.facts.fileMissing && editable.snapshot()?.capabilities.storage === false;

  return (
    <Section title={where()} footer={locked() ? t("appTaskDirLocked") : undefined}>
      <FieldRow
        title={t("saveDir")}
        description={folderName(props.facts.saveDir)}
        copy={isAppFolder(props.facts.saveDir) ? undefined : props.facts.saveDir}
        onEdit={movable() ? folder.open : undefined}
        loading={loading()}
        busy={folder.busy()}
        error={folder.error()}
        testID="task-dir"
      />
      <FolderSheet picker={folder.picker} />
      <CopyState taskId={props.facts.taskId} />
      <If when={editableHost(props.facts)}>
        <If when={finished(props.facts)}>
          <Category facts={props.facts} />
        </If>
        <If
          when={slot.shows("tags")}
          else={
            <FieldRow
              title={t("taskEditTags")}
              value={tags().length === 0 ? t("detailNotSet") : undefined}
              description={tags().length === 0 ? undefined : tags().join(" · ")}
              copy={tags().join(", ")}
              onEdit={() => slot.open("tags")}
              loading={loading()}
              testID="task-tags"
            />
          }
        >
          <TagsEditor taskId={props.facts.taskId} />
        </If>
      </If>
    </Section>
  );
}

/** 完成后复制到用户文件夹的进展；没存好的可以点开处理。名单只含此手机上的下载。 */
function CopyState(props: { taskId: string }): JSX.Element {
  const { hostId } = usePageHost();
  const item = () => (hostId === LOCAL_HOST_ID ? exportItems().find(({ taskId }) => taskId === props.taskId) : undefined);
  return (
    <If when={item()}>
      {(copy) => (
        <Row
          title={t("appCopyTitle")}
          description={exportStateText(copy())}
          error={copy().state === "failed" ? (copy().text ?? t("appExportFailed")) : null}
          onPress={copy().state === "done" ? undefined : () => router.push({ name: "settings", page: "export" })}
          testID="task-copy"
        />
      )}
    </If>
  );
}

function Links(props: { facts: TaskFacts }): JSX.Element {
  const { data } = usePageHost();
  const { slot } = useTaskScope();
  const url = () => (linkShown(props.facts.url) ? copyableShareUrl(props.facts) : "");
  const page = () => sourcePageUrl(props.facts);
  const replaceable = () => !finished(props.facts) && !isOpenRecording(props.facts) && isReplaceableUrl(props.facts.url);
  /** 失败的横幅里已经有「更换链接」。 */
  const offered = () => props.facts.status === TASK_STATUS.error && explainFailure(props.facts.errorMessage).fixes.includes("link");
  return (
    <If when={url() !== "" || page() !== null}>
      <Section title={t("taskInfoColumnUrl")}>
        <If when={url() !== ""}>
          <FieldRow title={t("downloadUrl")} description={shorten(url())} copy={url()} testID="task-link" />
          <If when={replaceable()}>
            <If
              when={slot.shows("link")}
              else={
                <If when={!offered()}>
                  <Row
                    title={t("webChangeUrl")}
                    tone="primary"
                    accessory="none"
                    readOnly={data.readonly()}
                    onPress={() => slot.open("link")}
                    testID="task-link-edit"
                  />
                </If>
              }
            >
              <LinkEditor taskId={props.facts.taskId} />
            </If>
          </If>
        </If>
        <If when={page()}>
          {(address) => (
            <FieldRow
              title={t("appTaskSourcePage")}
              description={shorten(address())}
              copy={address()}
              button={{ icon: pageIcon(), label: t("detailOpenSourcePage"), onPress: () => void openPage(address()) }}
              testID="task-source-page"
            />
          )}
        </If>
      </Section>
    </If>
  );
}

/** 没下完、又带着期望哈希的任务。它只能在新建时给，写明什么时候核对。 */
function PendingChecksum(props: { facts: TaskFacts }): JSX.Element {
  const checksum = () => (finished(props.facts) || props.facts.isDirectory ? "" : props.facts.checksum);
  return (
    <If when={checksum()}>
      {(expected) => (
        <Section title={t("appHashTitle")} footer={t("appHashOnDone")}>
          <FieldRow title={t("fileHashExpected")} description={expected()} copy={expected()} testID="task-checksum" />
        </Section>
      )}
    </If>
  );
}

/** `curve`：头部没有画曲线时画在这里。 */
function SpeedRecord(props: { record: TaskSpeedHistoryDto; curve: boolean }): JSX.Element {
  return (
    <Section title={t("appTaskSpeedRecord")} testID="task-speed-record">
      <View class="p-4">
        <Stats items={recordStats(props.record)} />
      </View>
      <If when={props.curve}>
        <RecordCurve record={props.record} plain />
      </If>
    </Section>
  );
}

function Records(props: { facts: TaskFacts }): JSX.Element {
  const { data } = usePageHost();
  const time = (raw: string): string | null => {
    const seconds = parseTimestampSecs(raw);
    return seconds ? fmt.dateTime(seconds) : null;
  };
  const created = () => time(props.facts.createdAt);
  const completed = () => (finished(props.facts) ? time(props.facts.completedAt) : null);
  const feed = computed(() => data.daemonField("rssSources")?.find((source) => source.sourceId === props.facts.rssSourceId));
  const group = computed(() => data.daemonField("groups")?.find((item) => item.groupId === props.facts.groupId));
  return (
    <Section title={t("appTaskRecords")}>
      <If when={group()}>
        {(owner) => (
          <Row
            title={t("mobileGroupLabel")}
            value={owner().name}
            onPress={() => router.push({ name: "group", groupId: owner().groupId })}
            testID="task-group"
          />
        )}
      </If>
      <If when={feed()}>
        {(source) => (
          <Row
            title={t("rssSourceLabel")}
            value={source().name || source().url}
            onPress={() => router.push({ name: "rssSource", sourceId: source().sourceId })}
            testID="task-rss"
          />
        )}
      </If>
      <If when={created()}>{(text) => <FieldRow title={t("mobileCreatedAt")} value={text()} copy={text()} />}</If>
      <If when={completed()}>{(text) => <FieldRow title={t("downloadSortCompletedAt")} value={text()} copy={text()} />}</If>
      <FieldRow title={t("mobileTaskId")} description={props.facts.taskId} copy={props.facts.taskId} testID="task-id" />
    </Section>
  );
}
