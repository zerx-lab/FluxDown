// 输入控件共用的外框：标签、输入区、说明或错误。
import type { JSX, ViewRef } from "nsh";
import { context, effect, reduceMotion, signal, untracked, View } from "nsh";
import { Icon } from "./Icon";
import { trackTyping } from "./ios/menusKeyboard";
import { revealTyping } from "./revealTyping";
import { Text } from "./Text";

export interface FieldFrameProps {
  /** 标签；`hideLabel` 时只给读屏。 */
  label: string;
  hideLabel?: boolean;
  /** 输入框下方的说明；有错误时让位给错误。 */
  hint?: string;
  /** 错误原因与怎么改。 */
  error?: string | null;
}

/** 输入框里的控件（如粘贴按钮）对所在输入框能做的事。 */
export interface FieldNote {
  /** 在说明行写一句话并由读屏播报，内容一变就消失；有错误时仍显示错误。null 为去掉。 */
  show(text: string | null): void;
  /** 现在的内容。 */
  content(): string;
  /** 输入框现在不能改，框里会改内容的控件也要停用。 */
  locked(): boolean;
}

const FieldNoteContext = context<FieldNote>({ show: () => {}, content: () => "", locked: () => false });

/** 组件体内调用，只在 `Field`、`TextArea` 的 `trailing` 里有效。 */
export const useFieldNote = (): FieldNote => FieldNoteContext();

export interface InputBoxProps {
  error?: string | null;
  disabled?: boolean;
  /** 行内排布与内边距。 */
  class?: string;
  children?: JSX.Element;
}

/** 输入区的底：获得焦点时描强调色，出错时描危险色。 */
export function InputBox(props: InputBoxProps): JSX.Element {
  return (
    <View
      class={`min-h-12 flex-row rounded-control border bg-muted transition-colors duration-120 ease-out focus-within:border-primary ${props.error ? "border-destructive" : "border-transparent"} ${props.disabled ? "opacity-40" : ""} ${props.class ?? ""}`}
    >
      {props.children}
    </View>
  );
}

/**
 * 错误行：图标加文字，出现时读屏播报。
 * `selectable`：长按可选中文字。放在能点或能长按的行里不要给：Android 长按时会同时弹出菜单与文字选择条。
 * `lines`：最多几行，不给就写全；读屏总是念全文。
 */
export function ErrorLine(props: { text: string; selectable?: boolean; lines?: number }): JSX.Element {
  return (
    <View class="flex-row items-start gap-1.5" accessible accessibilityLiveRegion="polite" accessibilityLabel={props.text}>
      <View class="pt-0.5">
        <Icon name="circle-alert" size={16} tone="destructive" />
      </View>
      <Text variant="meta" tone="destructive" class="shrink" selectable={props.selectable} lines={props.lines}>
        {props.text}
      </Text>
    </View>
  );
}

export interface FieldFrameSlots {
  /** 收到说明行的引用，交给输入控件的 `accessibilityDescribedBy`。 */
  describe: (line: ViewRef) => void;
  /** 输入框的内容与能不能改，框里有 `trailing` 控件时给出，见 `FieldNote`。 */
  content?: string;
  locked?: boolean;
  children: JSX.Element;
}

export function FieldFrame(props: FieldFrameProps & FieldFrameSlots): JSX.Element {
  const note = signal<string | null>(null);
  const scope: FieldNote = {
    show: note.set,
    content: () => untracked(() => props.content ?? ""),
    locked: () => props.locked === true,
  };
  effect(() => {
    void props.content;
    note.set(null);
  });
  const markTyping = trackTyping();
  let frame: ViewRef | undefined;
  let focused = false;
  // 系统只保证输入框本身不被键盘挡住，标签与说明也要看得见。正在输入的页面与面板都排在键盘上方，露出来就不会被挡。
  const reveal = (animated: boolean) => {
    if (focused) frame?.reveal({ vertical: "nearest", animated });
  };
  // 键盘与旋转有系统动画，直接到位。
  revealTyping(() => reveal(false));
  return (
    <View
      ref={(view) => {
        frame = view;
      }}
      class="self-stretch"
      onFocusIn={() => {
        focused = true;
        markTyping(true);
        reveal(!reduceMotion());
      }}
      onFocusOut={() => {
        focused = false;
        markTyping(false);
      }}
      // 说明出现、换成错误或多行输入增高。
      onLayout={() => reveal(false)}
    >
      <If when={!props.hideLabel}>
        <View class="pb-1.5" accessibilityElementsHidden>
          <Text variant="meta" weight="medium">
            {props.label}
          </Text>
        </View>
      </If>
      <FieldNoteContext.Provider value={scope}>{props.children}</FieldNoteContext.Provider>
      <View ref={props.describe}>
        <If
          when={props.error}
          else={
            <If
              when={note()}
              else={
                <If when={props.hint}>
                  {(hint) => (
                    <Text variant="meta" tone="muted" class="pt-1.5">
                      {hint()}
                    </Text>
                  )}
                </If>
              }
            >
              {(text) => (
                <View class="pt-1.5" accessible accessibilityLiveRegion="polite" accessibilityLabel={text()}>
                  <Text variant="meta" tone="muted">
                    {text()}
                  </Text>
                </View>
              )}
            </If>
          }
        >
          {(error) => (
            <View class="pt-1.5">
               <ErrorLine text={error()} selectable />
            </View>
          )}
        </If>
      </View>
    </View>
  );
}
