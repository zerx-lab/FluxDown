// 选择面板：单选选中即关闭；多选在面板内勾选，用「完成」关闭。可搜索。
import type { JSX } from "nsh";
import { computed, List, safeArea, signal, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { Button } from "./Button";
import { SearchField } from "./Field";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { hairline } from "./marks";
import { Sheet, type SheetProps } from "./Sheet";
import { uiStrings } from "./strings";
import { Text } from "./Text";

export interface SelectOption<K extends string = string> {
  key: K;
  label: string;
  /** 第二行：说明，或不可选的原因。 */
  detail?: string;
  icon?: IconName;
  disabled?: boolean;
}

type SelectSheetBase<K extends string> = Pick<SheetProps, "open" | "onClose" | "onExited" | "title" | "description" | "testID"> & {
  options: readonly SelectOption<K>[];
  /** 顶部搜索框，按名称与说明过滤；选项超过 12 个时给出。 */
  searchable?: boolean;
  searchPlaceholder?: string;
};

export type SelectSheetProps<K extends string = string> = SelectSheetBase<K> &
  (
    | {
        multiple?: false;
        selected: K | null;
        /** 选中后面板自行请求关闭（`onClose`，原因 `button`）。 */
        onSelect: (key: K) => void;
      }
    | {
        multiple: true;
        selected: readonly K[];
        /** 每次勾选后的完整选择，顺序同 `options`。 */
        onChange: (keys: K[]) => void;
        /** 主按钮文字，写出结果，如「移动到 3 个队列」；缺省「完成」。 */
        doneLabel?: string;
        /** 主按钮会执行动作、而一项都没选时给 true：按不下去，要离开用左上角的关闭。 */
        doneDisabled?: boolean;
        /** 按了主按钮，随后面板请求关闭。右上角的关闭不算，主按钮会执行动作时用它区分。 */
        onDone?: () => void;
      }
  );

/** 超过这个数量用两段高度，列表只创建看得见的行。 */
const LONG = 8;

export function SelectSheet<K extends string>(props: SelectSheetProps<K>): JSX.Element {
  const long = () => props.searchable === true || props.options.length > LONG;
  return (
    <Sheet
      open={props.open}
      onClose={props.onClose}
      onExited={props.onExited}
      title={props.title}
      description={props.description}
      size={long() ? "full" : "auto"}
      scroll={!long()}
      padded={false}
      testID={props.testID}
      footer={
        props.multiple ? (
          <Button
            label={props.doneLabel ?? uiStrings().done}
            disabled={props.doneDisabled}
            onPress={() => {
              if (props.multiple) props.onDone?.();
              props.onClose({ reason: "button" });
            }}
          />
        ) : undefined
      }
    >
      <Options sheet={props} long={long()} />
    </Sheet>
  );
}

function Options<K extends string>(props: { sheet: SelectSheetProps<K>; long: boolean }): JSX.Element {
  const query = signal("");
  const shown = computed(() => {
    const needle = query().trim().toLowerCase();
    if (needle === "") return props.sheet.options;
    return props.sheet.options.filter((option) => `${option.label}\n${option.detail ?? ""}`.toLowerCase().includes(needle));
  });
  const chosen = computed(() => new Set<K>(props.sheet.multiple ? props.sheet.selected : props.sheet.selected === null ? [] : [props.sheet.selected]));

  const choose = (key: K) => {
    const sheet = props.sheet;
    Haptics.selection();
    if (!sheet.multiple) {
      sheet.onSelect(key);
      sheet.onClose({ reason: "button" });
      return;
    }
    const next = new Set(chosen());
    if (!next.delete(key)) next.add(key);
    sheet.onChange(sheet.options.filter((option) => next.has(option.key)).map((option) => option.key));
  };

  const row = (option: () => SelectOption<K>, index: () => number) => (
    <OptionRow
      option={option()}
      divided={index() > 0}
      multiple={props.sheet.multiple === true}
      checked={chosen().has(option().key)}
      onPress={() => choose(option().key)}
    />
  );

  return (
    <If
      when={props.long}
      else={
        <Each of={shown()} key={(option) => option.key}>
          {row}
        </Each>
      }
    >
      <View class="min-h-0 flex-1">
        <If when={props.sheet.searchable}>
          <View class="px-4 pb-2">
            <SearchField value={query()} onChange={(value) => query.set(value)} placeholder={props.sheet.searchPlaceholder} />
          </View>
        </If>
        <List
          class="min-h-0 flex-1"
          each={shown()}
          keyExtractor={(option) => option.key}
          estimatedItemSize={56}
          keyboardDismissMode="on-drag"
          keyboardShouldPersistTaps="handled"
          contentStyle={{ paddingBottom: props.sheet.multiple ? 8 : safeArea().bottom + 16 }}
          empty={
            <View class="items-center px-4 py-8">
              <Text tone="muted">{uiStrings().noMatches}</Text>
            </View>
          }
        >
          {row}
        </List>
      </View>
    </If>
  );
}

interface OptionRowProps {
  option: SelectOption;
  divided: boolean;
  multiple: boolean;
  checked: boolean;
  onPress: () => void;
}

function OptionRow(props: OptionRowProps): JSX.Element {
  return (
    <BaseButton
      onPress={() => props.onPress()}
      disabled={props.option.disabled}
      role={props.multiple ? "checkbox" : "radio"}
      accessibilityState={{ checked: props.checked }}
      accessibilityLabel={props.option.label}
      accessibilityDescription={props.option.detail}
      class="min-h-14 flex-row items-center gap-3 px-4 transition-colors duration-120 ease-out active:bg-muted"
    >
      <If when={props.option.icon}>
        {(name) => <Icon name={name()} size={24} tone="muted" class={props.option.disabled ? "opacity-40" : ""} />}
      </If>
      <View class="min-w-0 flex-1 gap-0.5 self-stretch justify-center py-2.5">
        <If when={props.divided}>
          <View class="absolute -right-20 left-0 top-0 bg-border" style={{ height: hairline() }} />
        </If>
        <Text lines={2} weight={props.checked && !props.multiple ? "medium" : undefined} class={props.option.disabled ? "opacity-40" : ""}>
          {props.option.label}
        </Text>
        <If when={props.option.detail}>
          {(detail) => (
            <Text variant="meta" tone="muted">
              {detail()}
            </Text>
          )}
        </If>
      </View>
      <If
        when={props.multiple}
        else={
          <If when={props.checked}>
            <Icon name="check" size={24} tone="primary" />
          </If>
        }
      >
        <View
          class={`size-6 shrink-0 items-center justify-center rounded-inset border-2 transition-colors duration-120 ease-out ${props.checked ? "border-primary bg-primary text-primary-foreground" : "border-muted-foreground"} ${props.option.disabled ? "opacity-40" : ""}`}
        >
          <If when={props.checked}>
            <Icon name="check" size={16} />
          </If>
        </View>
      </If>
    </BaseButton>
  );
}
