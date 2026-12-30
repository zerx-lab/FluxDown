// 固定在底部的操作区：提交之前要知道的事，主按钮与「稍后」。键盘弹出时停在键盘上方，说明移进滚动区，不和输入框抢位置。
import type { JSX } from "nsh";
import { computed, platform, View } from "nsh";
import { launch } from "../../bridge";
import { t, translate } from "../../i18n";
import { statusCodeLabel } from "../../shared/downloads";
import type { Sheet } from "../../shell";
import { hosts, task } from "../../store";
import {
  Button,
  type ButtonAction,
  FloatingActions,
  Icon,
  type IconName,
  isCramped,
  isLandscape,
  isLargeText,
  readableGlass,
  Text,
  type TextTone,
} from "../../ui";
import type { NewTaskForm } from "./form";
import { optionNames } from "./options/model";
import { isAwaited } from "./pending";
import { type Blocker, contentBlocker, folderBlocker, isBlocked, type Remedy, targetBlocker, totalOf, underwayBlocker } from "./readiness";
import type { Duplicates } from "./results/duplicates";
import { isScheduled } from "./submit";

export interface ActionNotesProps {
  form: NewTaskForm;
  duplicates: Duplicates;
  /** 上一次的结果可以怎么处理；`info` 时不是出错。 */
  remedy: { action: ButtonAction; tone: "error" | "info" } | null;
  /** 等了很久还没有答复，外部确认窗可以先关掉。 */
  overdue: boolean;
  /** 正在提交，但还没有连上，什么也没有发出。 */
  unsent: boolean;
  /** 提交前正在查链接时写的话；没有在查时为 null。 */
  checking: string | null;
  /** 去另一个面板处理主机的问题，处理完回来；缺省时离不开这个面板，只写原因。 */
  onLeave?: (sheet: Sheet) => void;
  /** 去目标主机的设置里打开；缺省时同上。 */
  onSettings?: (remedy: Extract<Remedy, { kind: "settings" }>) => void;
  /** 去看已有的任务；缺省时没有任务页可去。 */
  onShowTask?: (taskId: string) => void;
}

export interface ActionBarProps {
  form: NewTaskForm;
  duplicates: Duplicates;
  onStart: () => void;
  onLater: () => void;
  onPasteAndStart: () => void;
  /** 停下逐条发送，没有发出的留在表单里。 */
  onStop: () => void;
  /** 提交前正在查链接。 */
  checking: boolean;
  /** 不查了，回到表单。 */
  onCancelCheck: () => void;
}

interface Notice {
  tone: Blocker["tone"] | "info";
  text: string;
  detail?: string;
  action?: ButtonAction;
}

/** 有链接上次没有得到答复。 */
export function awaitedHost(form: NewTaskForm): string | null {
  const destination = form.destination();
  if (destination.kind !== "host") return null;
  return form.links().some(({ url }) => isAwaited(destination.hostId, url)) ? destination.hostId : null;
}

/** 主按钮要写成「再下载一份」。上次没有得到答复时，列表里的可能正是那一次建的，先问清再说。 */
export const offersAgain = (form: NewTaskForm, duplicates: Duplicates): boolean =>
  duplicates.repeated() && awaitedHost(form) === null;

export function ActionNotes(props: ActionNotesProps): JSX.Element {
  const blocker = computed(() => targetBlocker(props.form) ?? underwayBlocker(props.form) ?? contentBlocker(props.form));
  /** 一次只说一件：正在等什么，没有成功的原因，不能提交的原因，链接重复。没填内容时也说目标的问题，免得填完才发现发不出去。 */
  const notice = (): Notice | null => {
    const { form, duplicates } = props;
    if (props.checking !== null) return { tone: "waiting", text: props.checking };
    const waiting = form.busy() ? waitingNotice(form, props) : null;
    if (waiting !== null) return waiting;
    // 因为目录写不进去而换目录时，上一次的原因还在，先说正在检查。
    const checking = folderBlocker(form);
    if (checking !== null) return checking;
    const failure = form.failure();
    if (failure !== null) return { tone: props.remedy?.tone ?? "error", text: failure, action: props.remedy?.action };
    const problem = blocker();
    if (problem !== null) return { tone: problem.tone, text: problem.text, action: actionOf(problem, props) };
    const awaited = awaitedHost(form);
    // 正在问的这一次也算没有答复，按钮上已经有进度。
    if (awaited !== null) return form.busy() ? null : { tone: "info", text: t("appNewAwaited", { host: hosts.name(awaited) }) };
    return duplicates.repeated() ? knownNotice(duplicates.taskId(), props.onShowTask) : null;
  };
  const ignored = (): Notice | null => {
    const ids = props.form.destination().kind === "host" ? props.form.ignoredOptions() : [];
    if (ids.length === 0) return null;
    const names = optionNames(ids);
    return { tone: "info", text: t(ids.includes("startAt") ? "appNewIgnoredStart" : "appNewIgnored", { names }) };
  };
  return (
    <>
      <If when={ignored()}>{(current) => <NoticeRow notice={current()} testID="new-ignored" />}</If>
      <If when={notice()}>{(current) => <NoticeRow notice={current()} testID="new-reason" />}</If>
    </>
  );
}

/** 键盘弹出后放不下两个按钮和输入框：「稍后」移进滚动区。横屏时操作区在侧边，不占输入框的高度。 */
export const movesLater = (): boolean => isCramped() && !isLandscape();

export function LaterButton(props: { form: NewTaskForm; onLater: () => void }): JSX.Element {
  const available = () => {
    const { form } = props;
    return !form.isEmpty() && form.destination().kind === "host" && !isScheduled(form.options());
  };
  return (
    <If when={available()}>
      <Button
        variant="secondary"
        label={t("changelogLater")}
        accessibilityHint={t("appNewLaterHint")}
        disabled={props.form.busy() || isBlocked(props.form)}
        onPress={props.onLater}
        testID="new-later"
      />
    </If>
  );
}

export function ActionBar(props: ActionBarProps): JSX.Element {
  const busy = () => props.form.busy() || props.checking;
  const blocked = computed(() => isBlocked(props.form));
  /** 并排放不下。主按钮在最上面：底部区放不下时从顶部显示。 */
  const stacked = () => isLargeText() || isLandscape();
  const label = () => {
    const sending = props.form.sending();
    if (sending !== null) return t("mobileDispatchSending", { done: sending.done, total: sending.total });
    return offersAgain(props.form, props.duplicates) ? t("appNewAgain") : startLabel(props.form);
  };
  const secondary = () => (
    <>
      <If when={!movesLater() && !props.checking}>
        <LaterButton form={props.form} onLater={props.onLater} />
      </If>
      <If when={props.form.sending() !== null}>
        <Button variant="secondary" label={t("progressWindowStop")} onPress={props.onStop} testID="new-stop" />
      </If>
      <If when={props.checking}>
        <Button variant="secondary" label={t("cancel")} onPress={props.onCancelCheck} testID="new-check-cancel" />
      </If>
    </>
  );
  return (
    <If
      when={props.form.isEmpty()}
      else={
        <View class={stacked() ? "gap-2" : "flex-row gap-2"}>
          <If when={!stacked()}>{secondary()}</If>
          <View class={stacked() ? "" : "min-w-0 flex-1"}>
            <Button block label={label()} busy={busy()} disabled={blocked()} onPress={props.onStart} testID="new-start-button" />
          </View>
          <If when={stacked()}>{secondary()}</If>
        </View>
      }
    >
      <Button
        block
        icon="clipboard-paste"
        label={t("appPasteAndDownload")}
        busy={busy()}
        disabled={targetBlocker(props.form) !== null}
        onPress={props.onPasteAndStart}
        testID="new-paste-start"
      />
    </If>
  );
}

function startLabel(form: NewTaskForm): string {
  if (form.recordFlv()) return t("recordHttpFlv");
  const total = totalOf(form);
  if (form.destination().kind === "devices") return total <= 1 ? t("mobileDispatchSend") : t("appDispatchMany", { n: total });
  if (total > 1) return t("appNewStartMany", { n: total });
  return isScheduled(form.options()) ? t("appNewStartScheduled") : t("startDownload");
}

function actionOf({ remedy }: Blocker, { onLeave, onSettings }: ActionNotesProps): ButtonAction | undefined {
  switch (remedy?.kind) {
    case "retry":
      return { label: t("mobileRetry"), onPress: remedy.retry };
    case "elsewhere":
      return onLeave === undefined ? undefined : { label: remedy.label, onPress: () => onLeave(remedy.sheet) };
    case "settings":
      return onSettings === undefined ? undefined : { label: t("appNewOpenSettings"), onPress: () => onSettings(remedy) };
    case undefined:
      return undefined;
  }
}

/** 外部确认窗刚提交时关不掉，要说明在等谁；应用里的面板可以先关，按钮上的进度就够了。 */
function waitingNotice(form: NewTaskForm, { overdue, unsent }: ActionNotesProps): Notice | null {
  if (launch.surface !== "capture") return null;
  // 窗口关掉后界面随之结束，没有发出的不会再发。
  if (overdue && unsent) return { tone: "waiting", text: t("appNewOverdueUnsent") };
  const destination = form.destination();
  if (destination.kind === "devices") return { tone: "waiting", text: t(overdue ? "appNewOverdueDevice" : "appNewWaitingDevice") };
  return { tone: "waiting", text: t(overdue ? "appNewOverdueHost" : "appNewWaitingHost", { host: hosts.name(destination.hostId) }) };
}

/** 写明是哪个任务、什么状态；要再下一份就按主按钮。 */
function knownNotice(taskId: string | undefined, onShow: ActionNotesProps["onShowTask"]): Notice {
  const existing = taskId === undefined ? undefined : task(taskId);
  return {
    tone: "info",
    text: t("appNewKnownTitle"),
    detail: existing && [existing.fileName || existing.url, statusCodeLabel(translate, existing.status)].join(" · "),
    action: taskId === undefined || onShow === undefined ? undefined : { label: t("mobileRssOpenTask"), onPress: () => onShow(taskId) },
  };
}

const LOOKS: Record<Notice["tone"], { icon: IconName; iconTone: TextTone; tone: TextTone }> = {
  error: { icon: "circle-alert", iconTone: "destructive", tone: "destructive" },
  waiting: { icon: "refresh-cw", iconTone: "muted", tone: "muted" },
  info: { icon: "info", iconTone: "primary", tone: "default" },
};

function NoticeRow(props: { notice: Notice; testID: string }): JSX.Element {
  const look = () => LOOKS[props.notice.tone];
  // iOS 的操作区浮在内容上，滚动边缘的渐隐遮不住下面的字，文字要有自己的底；与提示条同一种玻璃。
  const floats = platform.os === "ios" && FloatingActions();
  return (
    <View
      class={`flex-row flex-wrap items-center justify-between gap-x-2 ${floats ? "rounded-[24px] px-4 py-2.5" : ""}`}
      style={floats ? readableGlass() : undefined}
    >
      <View
        class="min-w-0 shrink grow basis-40 flex-row gap-2"
        accessible
        accessibilityLiveRegion="polite"
        accessibilityLabel={[props.notice.text, props.notice.detail].filter(Boolean).join(", ")}
        testID={props.testID}
      >
        <View class="pt-0.5">
          <Icon name={look().icon} size={16} tone={look().iconTone} />
        </View>
        <View class="min-w-0 shrink">
          <Text variant="meta" tone={look().tone} selectable>
            {props.notice.text}
          </Text>
          <If when={props.notice.detail}>
            {(detail) => (
              <Text variant="meta" tone="muted" lines={2}>
                {detail()}
              </Text>
            )}
          </If>
        </View>
      </View>
      <If when={props.notice.action}>
        {(action) => <Button variant="ghost" size="sm" label={action().label} onPress={() => action().onPress()} testID="new-remedy" />}
      </If>
    </View>
  );
}
