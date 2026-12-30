// 没下完的任务能随手调的几项：限速、队列、计划、分类。改过的值用强调色，默认值不抢眼。
import type { JSX } from "nsh";
import { computed, signal, View } from "nsh";
import { LOCAL_HOST_ID } from "../../bridge";
import { fmt, t, translate } from "../../i18n";
import { categoriesFromPreference, categoryLabel, queueLabelById } from "../../shared/downloads";
import { CUSTOM_CATEGORIES_PREF_KEY, MAIN_QUEUE_ID } from "../../shared/protocol";
import { confirm, folderName, router, usePageHost } from "../../shell";
import { Card, OptionGrid, OptionTile, type OptionTileProps, SelectSheet, Text } from "../../ui";
import type { TaskChange } from "./edit";
import { useSaving } from "./editing";
import { LimitEditor } from "./editors";
import { FieldRow } from "./fields";
import { downloadLimitOf, isOpenRecording, startsAt } from "./rules";
import { ScheduleSheet } from "./Schedule";
import { type TaskFacts, useTaskScope } from "./scope";

export function Options(props: { facts: TaskFacts }): JSX.Element {
  const { data, hostId } = usePageHost();
  const { editable, slot } = useTaskScope();
  const queueId = () => props.facts.queueId || MAIN_QUEUE_ID;
  const limit = () => downloadLimitOf(props.facts);
  /** 旧主机不提供限速、计划、分类这些属性。 */
  const full = () => props.facts.properties !== undefined && !isOpenRecording(props.facts);
  const planned = () => startsAt(props.facts.properties);
  const schedulable = () => editable.snapshot()?.capabilities.schedule === true;
  return (
    <View class="gap-3 self-stretch" testID="task-options">
      <OptionGrid>
        <If when={full()}>
          <Tile
            icon="gauge"
            title={t("speedLimitTitle")}
            value={limit() > 0 ? `${fmt.bytes(limit())}/s` : t("appTaskNoLimit")}
            changed={limit() > 0}
            onPress={() => slot.open("limit")}
            testID="task-limit"
          />
        </If>
        <Tile
          icon="layers"
          title={t("taskQueueLabel")}
          value={queueLabelById(translate, data.daemonField("queues") ?? [], queueId())}
          changed={queueId() !== MAIN_QUEUE_ID}
          onPress={() => router.present({ name: "moveToQueue", taskIds: [props.facts.taskId] })}
          testID="task-queue"
        />
        <If when={full() && (schedulable() || planned() > 0)}>
          <ScheduleTile facts={props.facts} fixed={!schedulable()} />
        </If>
        <If when={full()}>
          <Category facts={props.facts} tile />
        </If>
      </OptionGrid>
      {/* 手机的引擎随应用停下，系统也不会为计划唤起它；其他主机一直在运行，不用说明。 */}
      <If when={full() && planned() > 0 && hostId === LOCAL_HOST_ID}>
        <View class="px-1">
          <Text variant="meta" tone="muted">
            {t("appTaskStartPhoneHint")}
          </Text>
        </View>
      </If>
      <If when={slot.shows("limit")}>
        <Card>
          <LimitEditor taskId={props.facts.taskId} />
        </Card>
      </If>
    </View>
  );
}

function Tile(props: OptionTileProps): JSX.Element {
  const { data } = usePageHost();
  return (
    <OptionTile
      {...props}
      readOnly={props.readOnly || data.readonly()}
      accessibilityHint={props.readOnly ? undefined : t("appTaskEditField", { name: props.title })}
    />
  );
}

/** `fixed`：主机不让改，只写出时刻。 */
function ScheduleTile(props: { facts: TaskFacts; fixed: boolean }): JSX.Element {
  const { hostId } = usePageHost();
  const { editable } = useTaskScope();
  const choosing = signal(false);
  const saving = useSaving({ taskId: () => props.facts.taskId, what: "taskEditScheduledAt" });
  const planned = () => startsAt(props.facts.properties);
  return (
    <>
      <Tile
        icon="clock"
        title={t("taskEditScheduledAt")}
        value={planned() > 0 ? fmt.dateTime(planned()) : t("queueScheduleTimeUnset")}
        changed={planned() > 0}
        readOnly={props.fixed}
        onPress={() => choosing.set(true)}
        busy={saving.busy()}
        error={saving.failure()?.reason ?? null}
        testID="task-schedule"
      />
      <ScheduleSheet
        open={choosing()}
        hostId={hostId}
        value={planned()}
        onSelect={(at) => void saving.run(() => editable.save({ scheduledAt: at }, null))}
        onClose={() => choosing.set(false)}
      />
    </>
  );
}

/** 分类。没下完时是选项块，下完后是「保存位置」里的一行。 */
export function Category(props: { facts: TaskFacts; tile?: boolean }): JSX.Element {
  const { data } = usePageHost();
  const { editable } = useTaskScope();
  const choosing = signal(false);
  const saving = useSaving({ taskId: () => props.facts.taskId, what: "taskEditCategory" });
  const loading = () => editable.snapshot() === null;
  const movable = () => !props.facts.fileMissing && editable.snapshot()?.capabilities.storage !== false;
  const categories = computed(() =>
    categoriesFromPreference(data.agentField("preferences")?.values[CUSTOM_CATEGORIES_PREF_KEY])
      .filter(({ builtinType }) => builtinType !== "all" && builtinType !== "other")
      .map((dto) => ({ key: dto.id, label: categoryLabel(translate, dto), saveDir: dto.saveDir ?? "" })),
  );
  const category = () => props.facts.properties?.category ?? "";
  const name = () => categories().find(({ key }) => key === category())?.label ?? (category() || t("taskEditAutoCategory"));
  const categorize = async (key: string) => {
    if (key === category()) return;
    const before = editable.snapshot();
    const save = (change: TaskChange) => void saving.run(() => editable.save(change, before));
    const saveDir = categories().find((item) => item.key === key)?.saveDir ?? "";
    // 分类有自己的目录时先问要不要移动文件，不悄悄搬走。
    if (saveDir !== "" && saveDir !== props.facts.saveDir && movable()) {
      const choice = await confirm({
        title: t("appTaskMoveWithCategory"),
        message: folderName(saveDir),
        actions: [
          { id: "move", label: t("appTaskMoveFile") },
          { id: "keep", label: t("appTaskKeepFile") },
        ],
      });
      if (choice === null) return;
      if (choice === "move") return save({ category: key, saveDir });
    }
    return save({ category: key });
  };
  return (
    <>
      <If
        when={props.tile}
        else={
          <FieldRow
            title={t("taskEditCategory")}
            value={name()}
            onEdit={() => choosing.set(true)}
            loading={loading()}
            busy={saving.busy()}
            error={saving.failure()?.reason ?? null}
            testID="task-category"
          />
        }
      >
        <Tile
          icon="folder"
          title={t("taskEditCategory")}
          value={name()}
          changed={category() !== ""}
          disabled={loading()}
          onPress={() => choosing.set(true)}
          busy={saving.busy()}
          error={saving.failure()?.reason ?? null}
          testID="task-category"
        />
      </If>
      <SelectSheet
        open={choosing()}
        onClose={() => choosing.set(false)}
        title={t("taskEditCategory")}
        options={[{ key: "", label: t("taskEditAutoCategory") }, ...categories()]}
        selected={category()}
        onSelect={(key) => void categorize(key)}
        testID="task-category-sheet"
      />
    </>
  );
}
