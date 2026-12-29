// 任务详情。手机是推入的页面，平板是右栏。分段钉在标题栏下面，动作固定在底部，中间只挂载选中的一段。
import type { JSX } from "nsh";
import { computed, createMotion, untracked, View } from "nsh";
import { t } from "../../i18n";
import { isReplaceableUrl } from "../../shared/downloads";
import type { TaskDto } from "../../shared/protocol";
import { HostBanner, HostScoped, taskMenu, taskSections, usePageHost, usePageState } from "../../shell";
import { duration } from "../../theme";
import { Card, isShort, Page, Skeleton, Tabs } from "../../ui";
import { ActionBar } from "./ActionBar";
import { Connections } from "./Connections";
import { useEditable } from "./edit";
import { useEditSlot } from "./editing";
import { LogSection } from "./Log";
import { MiniStatus } from "./MiniStatus";
import { Overview } from "./Overview";
import { TaskScopeContext } from "./scope";
import { useLeaveWhenGone } from "./useLeaveWhenGone";

interface Tab {
  id: string;
  order: number;
  title: string;
  component: (props: { taskId: string }) => JSX.Element;
}

/** 缺省的一段。头部的卡片在这里，完整的文件名也只在这里。 */
const OVERVIEW = "overview";

const OWN: readonly { id: string; order: number; title: () => string; visible: (task: TaskDto) => boolean; component: Tab["component"] }[] = [
  { id: OVERVIEW, order: 10, title: () => t("groupDetailOverviewTab"), visible: () => true, component: Overview },
  // 线程、代理与请求头只对网址下载有意义；其他来源登记自己的分段。
  { id: "connections", order: 40, title: () => t("settingsTabConnection"), visible: ({ url }) => isReplaceableUrl(url), component: Connections },
  { id: "log", order: 90, title: () => t("detailTabLog"), visible: () => true, component: LogSection },
];

const sameTabs = (left: readonly Tab[], right: readonly Tab[]): boolean =>
  left.length === right.length && left.every((tab, index) => tab.id === right[index]!.id && tab.title === right[index]!.title);

export function TaskPage(props: { params: { taskId: string } }): JSX.Element {
  useLeaveWhenGone(() => props.params.taskId);
  return <HostScoped>{() => <Detail taskId={props.params.taskId} />}</HostScoped>;
}

function Detail(props: { taskId: string }): JSX.Element {
  const { data } = usePageHost();
  const taskId = () => props.taskId;
  const exists = computed(() => data.task(taskId()) !== undefined);
  const editable = useEditable(taskId);
  const slot = useEditSlot(taskId, editable);

  const tabs = computed<readonly Tab[]>(
    () => {
      const dto = data.task(taskId());
      if (dto === undefined) return [];
      return [...OWN, ...taskSections()]
        .filter((entry) => entry.visible(dto))
        .map(({ id, order, title, component }) => ({ id, order, title: title(), component }))
        .sort((left, right) => left.order - right.order);
    },
    { equals: sameTabs },
  );
  const chosen = usePageState("section", () => OVERVIEW);
  // 选中的一段不再适用时（如做种结束）回到第一段。
  const current = computed(() => tabs().find(({ id }) => id === chosen()) ?? tabs()[0], {
    equals: (left, right) => left?.id === right?.id,
  });
  const currentId = () => current()?.id ?? OVERVIEW;
  // 头部的卡片滚走，或换到别的分段，就看不到文件名了，由标题栏写出来。
  const name = () => data.taskView(taskId())?.name || t("mobileTaskDetail");
  const opened = untracked(currentId);
  let switched = false;

  return (
    <Page
      variant="pushed"
      title={currentId() === OVERVIEW ? t("mobileTaskDetail") : name()}
      compactTitle={name()}
      banner={<HostBanner />}
      contentKey={currentId()}
      pinned={
        exists() ? (
          <View class="gap-2" testID="task-tabs">
            <Tabs
              options={tabs().map(({ id, title: label }) => ({ key: id, label }))}
              selected={currentId()}
              onSelect={(id) => chosen.set(id)}
              accessibilityLabel={t("mobileTaskDetail")}
              testID="task-tab"
            />
            {/* 矮窗口里把地方留给内容。 */}
            <If when={currentId() !== OVERVIEW && !isShort()}>
              <MiniStatus taskId={taskId()} onPress={() => chosen.set(OVERVIEW)} />
            </If>
          </View>
        ) : undefined
      }
      footer={exists() ? <ActionBar taskId={taskId()} /> : undefined}
      footerYields
      actions={
        exists() ? [{ id: "task-more", icon: "ellipsis", label: t("moreActions"), menu: taskMenu("detail", [data.task(taskId())!]) }] : undefined
      }
    >
      <If when={exists()} else={<Loading />}>
        <TaskScopeContext.Provider value={{ editable, slot }}>
          <Each of={current() === undefined ? [] : [current()!]} key={(tab) => tab.id}>
            {(tab) => {
              const { id, component: Body } = untracked(tab);
              // 打开页面时已有转场，只在切换时淡入。
              switched ||= id !== opened;
              return (
                <FadeIn play={switched}>
                  <Body taskId={taskId()} />
                </FadeIn>
              );
            }}
          </Each>
        </TaskScopeContext.Provider>
      </If>
    </Page>
  );
}

/** 换上的内容淡入，不位移。`play` 只看第一次的值。 */
function FadeIn(props: { play: boolean; children: JSX.Element }): JSX.Element {
  if (!untracked(() => props.play)) return <View class="self-stretch">{props.children}</View>;
  const motion = createMotion({
    enter: { keyframes: { opacity: [0, 1] }, ignoreReduceMotion: true },
    duration: duration.fast,
    easing: "easeOut",
  });
  return (
    <View class="self-stretch" style={motion.style}>
      {props.children}
    </View>
  );
}

/** 任务表还没到。 */
function Loading(): JSX.Element {
  return (
    <View class="self-stretch" accessible accessibilityLabel={t("mobileTasksLoading")}>
      <Card padding="md">
        <View class="flex-row items-center gap-4">
          <Skeleton width={64} height={64} />
          <View class="flex-1 gap-2">
            <Skeleton width="80%" height={20} />
            <Skeleton width="50%" height={14} />
          </View>
        </View>
        <Skeleton height={12} />
      </Card>
    </View>
  );
}
