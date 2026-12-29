// 选择面板共用的部件：单选行、任务名、底部操作区。
import type { JSX } from "nsh";
import { effect, signal, View } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import type { SelectionRequestDto } from "../../shared/protocol";
import { hasSelectionDeadline } from "../../shared/protocol";
import { appVisible } from "../../shell";
import { session, task } from "../../store";
import { Badge, Button, FileIcon, type FileIconProps, hairline, isLargeText, Text } from "../../ui";
import { nameOrLink } from "../task/name";

export interface ChoiceRowProps {
  title: string;
  detail?: string;
  badge?: string;
  /** 名称与说明最多几行；来历不明的长文字要限。缺省不限。 */
  titleLines?: number;
  detailLines?: number;
  selected: boolean;
  disabled?: boolean;
  /** 与上一行之间画发丝线。 */
  divided: boolean;
  onSelect: () => void;
  testID?: string;
}

/** 单选行，放在 `Card` 里。选中后不关闭面板，结果写在主按钮上。 */
export function ChoiceRow(props: ChoiceRowProps): JSX.Element {
  return (
    <View
      role="radio"
      accessibilityState={{ checked: props.selected }}
      accessibilityLabel={[props.title, props.badge].filter(Boolean).join(" ")}
      accessibilityDescription={props.detail}
      disabled={props.disabled}
      onPress={() => {
        if (props.selected) return;
        Haptics.selection();
        props.onSelect();
      }}
      testID={props.testID}
      class="min-h-14 flex-row items-center gap-3 px-4 py-2.5 transition-colors duration-120 ease-out active:bg-muted"
    >
      <If when={props.divided}>
        <View class="absolute left-4 right-0 top-0 bg-border" style={{ height: hairline() }} />
      </If>
      <View
        class={`size-6 shrink-0 items-center justify-center rounded-full border-2 transition-colors duration-120 ease-out ${props.selected ? "border-primary bg-primary" : "border-muted-foreground"}`}
      >
        <View class={`size-2 rounded-full bg-primary-foreground ${props.selected ? "" : "opacity-0"}`} />
      </View>
      <View class="min-w-0 flex-1 gap-0.5">
        <View class="flex-row flex-wrap items-center gap-x-2">
          <Text weight="medium" numeric lines={props.titleLines}>
            {props.title}
          </Text>
          <If when={props.badge}>{(badge) => <Badge label={badge()} />}</If>
        </View>
        <If when={props.detail}>
          {(detail) => (
            <Text variant="meta" tone="muted" numeric lines={props.detailLines}>
              {detail()}
            </Text>
          )}
        </If>
      </View>
    </View>
  );
}

/** 请求属于哪个任务。任务名还没有时写链接。 */
export function TaskLine(props: { taskId: string; kind?: FileIconProps["kind"] }): JSX.Element {
  const name = () => {
    const current = task(props.taskId);
    return current === undefined ? "" : nameOrLink(current.fileName, current.originUrl || current.url);
  };
  return (
    <If when={name()}>
      {(text) => (
        <View class="flex-row items-center gap-3">
          <FileIcon name={text()} kind={props.kind} />
          <View class="min-w-0 flex-1">
            <Text lines={2}>{text()}</Text>
          </View>
        </View>
      )}
    </If>
  );
}

export interface AnswerBarProps {
  /** 写出结果的主按钮，如「下载 1080p」。 */
  label: string;
  busy: boolean;
  disabled?: boolean;
  error: string | null;
  onConfirm: () => void;
  /** 最早到时间的请求；没有截止时刻时不显示倒计时。 */
  deadline: Pick<SelectionRequestDto, "deadlineUnixMs">;
  /** 到时间会怎样，如「12 秒后自动重命名」。 */
  countdown: (seconds: number) => string;
  /** 不给出就没有取消按钮。 */
  cancel?: { label: string; hint: string; onPress: () => void };
}

export function AnswerBar(props: AnswerBarProps): JSX.Element {
  const seconds = signal<number | null>(null);
  effect(() => {
    const deadline = props.deadline;
    if (!hasSelectionDeadline(deadline)) {
      seconds.set(null);
      return;
    }
    if (!appVisible()) return;
    const tick = () => seconds.set(Math.max(0, Math.ceil((deadline.deadlineUnixMs - Date.now()) / 1000)));
    tick();
    const timer = setInterval(tick, 1000);
    return () => clearInterval(timer);
  });
  const note = () => {
    if (session.readonly()) return t("mobileHostConnStale");
    const left = seconds();
    if (left === null) return undefined;
    return left > 0 ? props.countdown(left) : t("appSelectionApplying");
  };
  return (
    <>
      <If when={props.error}>
        {(error) => (
          <View accessibilityLiveRegion="polite">
            <Text variant="meta" tone="destructive">
              {error()}
            </Text>
          </View>
        )}
      </If>
      <If when={note()}>
        {(text) => (
          <Text variant="meta" tone="muted" align="center" numeric>
            {text()}
          </Text>
        )}
      </If>
      <View class={isLargeText() ? "gap-2" : "flex-row gap-3"}>
        <If when={props.cancel}>
          {(cancel) => (
            <Button
              variant="secondary"
              label={cancel().label}
              accessibilityHint={cancel().hint}
              disabled={props.busy || session.readonly()}
              onPress={() => cancel().onPress()}
              testID="selection-cancel"
            />
          )}
        </If>
        <View class={isLargeText() ? "" : "min-w-0 flex-1"}>
          <Button
            block
            label={props.label}
            busy={props.busy}
            disabled={props.disabled || session.readonly()}
            onPress={() => props.onConfirm()}
            testID="selection-confirm"
          />
        </View>
      </View>
    </>
  );
}
