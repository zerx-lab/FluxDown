// 设置与信息行。放在 `Section` 或 `Card` 里；行间的发丝线由行自己画在上边缘之外，第一行的那条被容器裁掉。
import type { JSX } from "nsh";
import { computed, signal, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { isLargeText } from "./env";
import { ErrorLine } from "./FieldFrame";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { hairline, Spinner } from "./marks";
import { PAGE_MARGIN, type RowMargin } from "./pageHost";
import { type Slot, slot } from "./slot";
import { Text, type TextTone } from "./Text";
import { SwitchArea, type SwitchProps } from "./toggles";

export type RowToggle = Pick<SwitchProps, "checked" | "onChange">;

export interface RowAction {
  /** 动词开头，与滑动按钮、菜单里的同一项用同样的文字。 */
  label: string;
  onTrigger: () => void;
}

export interface RowProps {
  title: string;
  /** 标题最多几行，默认 3。 */
  titleLines?: 1 | 2 | 3;
  /** 第二行说明；不能改的原因也写在这里。 */
  description?: string;
  icon?: IconName;
  /** 左侧自定义件（`FileIcon`、`StatusDot`），给出后不画 `icon`；只作装饰，读屏跳过。 */
  leading?: JSX.Element;
  /** 右侧当前值；长路径用 `description`。 */
  value?: string;
  /** 右侧大小固定的控件：图标按钮、勾选、开关。自己接受点按，与 `onPress` 可以并存。 */
  control?: JSX.Element;
  /** 右侧带文字的控件：按钮、步进器、标签。大字号时移到文字下面，与 `control` 只给一个。 */
  trailing?: JSX.Element;
  onPress?: () => void;
  /** 整行就是一个开关；此时不看 `onPress`、`value`、`control` 与 `trailing`。 */
  toggle?: RowToggle;
  /**
   * 尾部图形，点它等于点整行：默认有 `onPress` 就是 `chevron`（进入下一级）；`menu` 就地选择，`external` 离开应用，
   * `copy` 复制这一行，`check` 标出当前选中的一项。
   */
  accessory?: Accessory | "none";
  /** 给出时点按在行下面展开或收起内容，尾部是随之翻转的箭头。 */
  expanded?: boolean;
  /** 只读：仍显示当前值，不能操作。 */
  readOnly?: boolean;
  /** 片刻之后就能按（如当前值还没取到）：先不响应，外观不变。 */
  disabled?: boolean;
  /** 正在处理：尾部换成转圈并拒绝再次按下。 */
  busy?: boolean;
  /** 保存失败等错误，写在行内。 */
  error?: string | null;
  /** 错误最多几行，默认写全。点开后能看到全文的列表行才限制。 */
  errorLines?: 1 | 2 | 3;
  /** 动作行的颜色。 */
  tone?: "default" | "primary" | "destructive";
  /** 平板双栏里的当前项。 */
  selected?: boolean;
  /** 默认 `container`。 */
  margin?: RowMargin;
  /**
   * 上边缘的发丝线。缺省画在行外，第一行的那条由 `Section`、`Card` 裁掉；
   * 放进 `List` 或 `SwipeRow` 时每行单独裁切，由外层写明要不要画（分组第一行传 false）。
   */
  separator?: boolean;
  accessibilityHint?: string;
  /** 读屏操作列表里的动作，要有 `onPress` 才生效。行上能滑动触发的动作都要在这里给出。 */
  actions?: readonly RowAction[];
  testID?: string;
}

const REGION = "min-h-14 flex-row items-center gap-3 transition-colors duration-120 ease-out";
const SIDES = { container: "px-4", page: PAGE_MARGIN } as const;
const END = { container: "pe-4", page: "pe-4 @[600px]:pe-6" } as const;
/** 尾部控件旁至少留给文字这么宽（含两侧边距与前面的图形），不够就把控件移到文字下面，说明不挤成一竖条。 */
const TEXT_ROOM = 208;

type Accessory = "chevron" | "menu" | "external" | "copy" | "check";

const ACCESSORIES: Record<Accessory, IconName> = {
  chevron: "chevron-right",
  menu: "chevrons-up-down",
  external: "external-link",
  copy: "copy",
  check: "check",
};

/** 名称之外的内容合成一句，读在名称后面。 */
function detailOf(props: RowProps): string | undefined {
  const parts = [props.value, props.description, props.error].filter(Boolean);
  return parts.length > 0 ? parts.join(", ") : undefined;
}

export function Row(props: RowProps): JSX.Element {
  const leading = slot(() => props.leading);
  const control = slot(() => props.control);
  const trailing = slot(() => props.trailing);
  const filled = () => control.filled() || trailing.filled();
  const width = signal(0);
  const trailingWidth = signal(0);
  const tight = computed(() => width() > 0 && width() - trailingWidth() < TEXT_ROOM);
  /** 带文字的控件移到文字下面。 */
  const stacked = () => trailing.filled() && (isLargeText() || tight());
  const locked = () => props.readOnly === true || props.busy === true || props.disabled === true;
  const margin = () => props.margin ?? "container";
  return (
    <If
      when={props.toggle !== undefined}
      else={
        <View
          class={`${stacked() ? "flex-col" : "flex-row items-center"} ${props.selected ? "bg-primary-soft" : ""}`}
          onLayout={trailing.filled() ? ({ bounds }) => width.set(Math.round(bounds.size.width)) : undefined}
        >
          <If
            when={props.onPress !== undefined}
            else={
              <View
                class={`${REGION} ${SIDES[margin()]} ${stacked() ? "" : "min-w-0 flex-1"}`}
                accessible={!filled()}
                accessibilityLabel={filled() ? undefined : props.title}
                accessibilityDescription={filled() ? undefined : detailOf(props)}
                testID={props.testID}
              >
                <Body row={props} leading={leading} />
              </View>
            }
          >
            <BaseButton
              onPress={() => props.onPress?.()}
              disabled={locked()}
              busy={props.busy}
              selected={props.selected}
              expanded={props.expanded}
              accessibilityLabel={props.title}
              accessibilityDescription={detailOf(props)}
              accessibilityHint={props.accessibilityHint}
              accessibilityActions={locked() ? undefined : props.actions?.map(({ label }, index) => ({ name: String(index), label }))}
              onAccessibilityAction={({ actionName }) => props.actions?.[Number(actionName)]?.onTrigger()}
              testID={props.testID}
              class={`${REGION} ${SIDES[margin()]} active:bg-muted ${stacked() ? "" : "min-w-0 flex-1"}`}
            >
              <Body row={props} leading={leading} />
            </BaseButton>
          </If>
          <If when={control.filled()}>
            <View class={`shrink-0 ${END[margin()]}`}>{control.view()}</View>
          </If>
          <If when={trailing.filled()}>
            <View class={stacked() ? `max-w-full self-start pb-2.5 ${SIDES[margin()]}` : `shrink-0 ${END[margin()]}`}>
              <View class="max-w-full" onLayout={({ bounds }) => trailingWidth.set(Math.round(bounds.size.width))}>
                {trailing.view()}
              </View>
            </View>
          </If>
        </View>
      }
    >
      <SwitchArea
        checked={props.toggle?.checked === true}
        onChange={(checked) => props.toggle?.onChange(checked)}
        disabled={locked()}
        accessibilityLabel={props.title}
        accessibilityDescription={detailOf(props)}
        accessibilityHint={props.accessibilityHint}
        testID={props.testID}
        class={`min-h-14 flex-row-reverse items-center gap-3 transition-colors duration-120 ease-out active:bg-muted ${SIDES[margin()]}`}
      >
        <View class="min-w-0 flex-1 flex-row items-center gap-3 self-stretch">
          <Body row={props} leading={leading} />
        </View>
      </SwitchArea>
    </If>
  );
}

function Body(props: { row: RowProps; leading: Slot }): JSX.Element {
  const expandable = () => props.row.expanded !== undefined && !props.row.busy;
  const accessory = (): Accessory | undefined => {
    const row = props.row;
    const kind = row.accessory ?? "chevron";
    if (kind === "none" || row.toggle || row.busy || expandable()) return undefined;
    // 勾是当前值，不能操作时也要看得见；其余的提示能点。
    return kind === "check" || (row.onPress && !row.readOnly) ? kind : undefined;
  };
  const tone = (): TextTone => (props.row.readOnly ? "muted" : (props.row.tone ?? "default"));
  return (
    <>
      <If
        when={props.leading.filled()}
        else={
          <If when={props.row.icon}>
            {(name) => <Icon name={name()} size={24} tone={props.row.tone && !props.row.readOnly ? props.row.tone : "muted"} />}
          </If>
        }
      >
        <View class="shrink-0" accessibilityElementsHidden>
          {props.leading.view()}
        </View>
      </If>
      <View class="min-w-0 flex-1 justify-center self-stretch py-2.5">
        {/* 从文字起点开始，越过尾部的控件画出容器，由容器裁齐。 */}
        <If when={props.row.separator !== false}>
          <View
            class="absolute start-0 -end-80 bg-border"
            style={{ top: props.row.separator ? 0 : -hairline(), height: hairline(), pointerEvents: "none" }}
          />
        </If>
        <View class={isLargeText() ? "gap-1.5" : "flex-row items-center gap-3"}>
          <View class={isLargeText() ? "gap-0.5" : "min-w-0 flex-1 gap-0.5"}>
            <Text tone={tone()} lines={props.row.titleLines ?? 3}>
              {props.row.title}
            </Text>
            <If when={props.row.description}>
              {(description) => (
                <Text variant="meta" tone="muted">
                  {description()}
                </Text>
              )}
            </If>
            <If when={props.row.error}>{(error) => <ErrorLine text={error()} lines={props.row.errorLines} />}</If>
          </View>
          <If when={!props.row.toggle && props.row.value}>
            {(value) => (
              <View class={isLargeText() ? "" : "max-w-[45%] shrink"}>
                <Text tone="muted" lines={2} align={isLargeText() ? "start" : "end"} numeric>
                  {value()}
                </Text>
              </View>
            )}
          </If>
        </View>
      </View>
      <If
        when={props.row.busy && !props.row.toggle}
        else={
          <If when={accessory()}>
            {(kind) => <Icon name={ACCESSORIES[kind()]} size={kind() === "check" ? 24 : 20} tone={kind() === "check" ? "primary" : "muted"} />}
          </If>
        }
      >
        <Spinner size={20} tone="muted" accessibilityLabel={null} />
      </If>
      <If when={expandable()}>
        <View class={`transition-transform duration-200 ease-out motion-reduce:transition-none ${props.row.expanded ? "rotate-180" : ""}`}>
          <Icon name="chevron-down" size={20} tone="muted" />
        </View>
      </If>
    </>
  );
}
