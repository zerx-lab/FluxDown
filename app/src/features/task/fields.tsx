// 详情里的一行：能改的点按修改，多数就地换成编辑区；其余点按复制。
import type { JSX, ViewRef } from "nsh";
import { effect, signal, untracked, View } from "nsh";
import { native } from "../../bridge";
import { t } from "../../i18n";
import { byteUnit } from "../../shared/files";
import { TASK_STATUS, type TaskDto } from "../../shared/protocol";
import { type PageHost, reasonOf, taskAction, toast, usePageHost } from "../../shell";
import { session } from "../../store";
import { Banner, Button, hairline, IconButton, type IconName, keyboardHeight, type NumberUnit, revealTyping, Row } from "../../ui";
import type { EditKey, Saver } from "./editing";
import { useTaskScope } from "./scope";

export async function copyText(text: string): Promise<void> {
  try {
    await native.clipboard.write({ text });
    toast.show({ text: t("detailLogCopied") });
  } catch (error) {
    toast.show({ tone: "error", text: reasonOf(error) });
  }
}

/** 限速的单位，跟随文件大小的写法。 */
export const speedUnits = (): readonly NumberUnit[] => [
  { key: "k", label: `${byteUnit(1)}/s`, factor: 1024 },
  { key: "m", label: `${byteUnit(2)}/s`, factor: 1024 * 1024, decimals: 1 },
];

export interface RowButton {
  icon: IconName;
  label: string;
  onPress: () => void;
}

export interface FieldRowProps {
  title: string;
  /** 短的当前值。 */
  value?: string;
  /** 长的当前值（路径、链接），或补充说明。 */
  description?: string;
  /** 点按复制的内容；空串或不给时这一行不能点。给了 `onEdit` 时不看它，复制由「更多」菜单给出。 */
  copy?: string;
  /** 点按修改。 */
  onEdit?: () => void;
  /** 可编辑的属性还没取到：先不能点，免得从空值改起。 */
  loading?: boolean;
  /** 右侧另一个按钮，如打开来源页。 */
  button?: RowButton;
  busy?: boolean;
  error?: string | null;
  testID?: string;
}

export function FieldRow(props: FieldRowProps): JSX.Element {
  const { data } = usePageHost();
  const press = () => {
    if (props.onEdit) return () => props.onEdit?.();
    return props.copy ? () => void copyText(props.copy!) : undefined;
  };
  const accessory = () => {
    if (props.onEdit) return "menu";
    // 短的值点按也能复制，但不逐行画图标；长的值多半就是为了复制才来看的。
    return props.copy && props.description && !props.button ? "copy" : "none";
  };
  const hint = () => {
    if (props.onEdit) return t("appTaskEditField", { name: props.title });
    return props.copy ? t("appTaskTapToCopy") : undefined;
  };
  return (
    <Row
      title={props.title}
      value={props.value}
      description={props.description}
      error={props.error}
      busy={props.busy}
      disabled={props.onEdit !== undefined && props.loading}
      readOnly={props.onEdit !== undefined && data.readonly()}
      accessory={accessory()}
      onPress={press()}
      accessibilityHint={hint()}
      testID={props.testID}
      control={
        props.button ? (
          <View class="-mr-3">
            <IconButton tone="muted" icon={props.button.icon} label={props.button.label} onPress={() => props.button?.onPress()} />
          </View>
        ) : undefined
      }
    />
  );
}

/** 可编辑的属性没有取到：写明原因并可重试。取到之前「修改」都不能点。 */
export function SettingsFailure(): JSX.Element {
  const { editable } = useTaskScope();
  return (
    <If when={editable.failure()}>
      {(reason) => (
        <Banner
          tone="warning"
          title={t("appTaskSettingsFailed")}
          message={reason()}
          actions={[{ label: t("mobileRetry"), onPress: editable.reload }]}
        />
      )}
    </If>
  );
}

/** 软键盘最迟多久弹出；过了还没有就是在用外接键盘。 */
const SOFT_KEYBOARD_MS = 400;

/** 编辑区的外框：内容与右下角的按钮。 */
export function EditorFrame(props: { actions: JSX.Element; testID?: string; children?: JSX.Element }): JSX.Element {
  let frame: ViewRef | undefined;
  const focused = signal(false);
  // 输入框自己会露出来，下面的按钮不会：键盘弹出时让整个编辑区都在键盘上方。放不下时输入框随后再露一次，以它为准。
  revealTyping(() => {
    if (untracked(focused)) frame?.reveal({ vertical: "nearest", animated: false });
  });
  effect(() => {
    if (!focused()) return;
    const timer = setTimeout(() => {
      if (untracked(keyboardHeight) === 0) frame?.reveal({ vertical: "nearest", animated: true });
    }, SOFT_KEYBOARD_MS);
    return () => clearTimeout(timer);
  });
  return (
    <View
      ref={(view) => {
        frame = view;
      }}
      class="gap-3 px-4 py-3"
      onFocusIn={() => {
        focused.set(true);
      }}
      onFocusOut={() => {
        focused.set(false);
      }}
      testID={props.testID}
    >
      <View class="absolute left-4 -right-40 bg-border" style={{ top: -hairline(), height: hairline(), pointerEvents: "none" }} />
      {props.children}
      <View class="flex-row flex-wrap justify-end gap-2">{props.actions}</View>
    </View>
  );
}

export interface EditorProps {
  edit: EditKey;
  saver: Saver;
  /** 缺省「保存」。 */
  saveLabel?: string;
  /** 内容还不能提交。 */
  disabled?: boolean;
  children?: JSX.Element;
}

/** 编辑区：输入框与下方的「取消」「保存」；别处改过同一项时换成二选一。 */
export function Editor(props: EditorProps): JSX.Element {
  const { data } = usePageHost();
  const { slot } = useTaskScope();
  const id = () => `task-${props.edit}-editor`;
  const blocked = () => props.disabled || data.readonly();
  return (
    <EditorFrame
      testID={id()}
      actions={
        <If
          when={props.saver.conflict()}
          else={
            <>
              <Button variant="ghost" size="sm" label={t("cancel")} disabled={props.saver.busy()} onPress={() => slot.close(props.edit)} />
              <Button
                variant="tonal"
                size="sm"
                label={props.saveLabel ?? t("taskEditSave")}
                busy={props.saver.busy()}
                disabled={blocked()}
                onPress={() => props.saver.save()}
                testID={`${id()}-save`}
              />
            </>
          }
        >
          <Button variant="ghost" size="sm" label={t("appTaskUseLatest")} onPress={() => props.saver.useLatest()} testID={`${id()}-latest`} />
          <Button
            variant="tonal"
            size="sm"
            label={t("appTaskUseMine")}
            disabled={blocked()}
            onPress={() => props.saver.useMine()}
            testID={`${id()}-mine`}
          />
        </If>
      }
    >
      {props.children}
    </EditorFrame>
  );
}

/** 任务此刻是失败的才返回。登记的动作只对当前主机有效，保存途中换了主机就不再继续。 */
function failedTask(host: PageHost, taskId: string): TaskDto | null {
  const dto = host.data.peekTask(taskId);
  return dto?.status === TASK_STATUS.error && untracked(() => session.hostId()) === host.hostId ? dto : null;
}

/** 失败的任务改好之后接着重试；别的状态保持不变。 */
export async function retryIfFailed(host: PageHost, taskId: string): Promise<void> {
  const dto = failedTask(host, taskId);
  if (dto !== null) await taskAction("resume")?.run([dto]);
}

/** 主机已经把任务停在失败上，但推送可能还没到：不看界面上的状态，直接接着开始。 */
export async function resumeStopped(host: PageHost, taskId: string): Promise<void> {
  const dto = host.data.peekTask(taskId);
  if (dto === undefined || untracked(() => session.hostId()) !== host.hostId) return;
  await taskAction("resume")?.run([{ ...dto, status: TASK_STATUS.error }]);
}

/** 在另一个目录从头下载；会丢掉进度时由动作自己先确认。任务不能重新下载时返回 false，什么也不做。 */
export async function startOver(host: PageHost, taskId: string, saveDir: string): Promise<boolean> {
  const dto = failedTask(host, taskId);
  const action = taskAction("redownload");
  if (dto === null || action?.state([dto]) !== "ready") return false;
  await action.run([{ ...dto, saveDir }]);
  return true;
}
