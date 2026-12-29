// 交互节点：button / switch / checkbox / select / input / textarea / tabs。
import { computed, effect, signal, untracked, View } from "nsh";
import type { ViewNode } from "../protocol";
import { Button, type ButtonVariant, Checkbox, Input, type Option, Select, Switch, Tabs } from "../ui";
import { usePortable } from "./context";
import { bool, num, optStr, records, str } from "./props";

type Props = { node: () => ViewNode };

const VARIANTS: readonly ButtonVariant[] = ["primary", "outline", "ghost", "danger"];

function options(node: ViewNode, name: string): Option[] {
  return records(node, name).map((item) => ({ value: str(item, "value"), label: str(item, "label") }));
}

export function ButtonNode(props: Props) {
  const { session } = usePortable();
  return (
    <Button
      label={str(props.node().p, "text")}
      variant={VARIANTS.find((variant) => variant === str(props.node().p, "variant")) ?? "outline"}
      disabled={bool(props.node(), "disabled")}
      loading={bool(props.node(), "loading")}
      onPress={() => session.send(props.node().id, { type: "press" })}
    />
  );
}

export function SwitchNode(props: Props) {
  const { session } = usePortable();
  return (
    <View style={{ alignItems: "flex-start" }}>
      <Switch
        checked={bool(props.node(), "checked")}
        disabled={bool(props.node(), "disabled")}
        label={optStr(props.node().p, "label")}
        onChange={(value) => session.send(props.node().id, { type: "change", value })}
      />
    </View>
  );
}

export function CheckboxNode(props: Props) {
  const { session } = usePortable();
  return (
    <View style={{ alignItems: "flex-start" }}>
      <Checkbox
        checked={bool(props.node(), "checked")}
        disabled={bool(props.node(), "disabled")}
        label={optStr(props.node().p, "label")}
        onChange={(value) => session.send(props.node().id, { type: "change", value })}
      />
    </View>
  );
}

export function SelectNode(props: Props) {
  const { session, label } = usePortable();
  const items = computed(() => options(props.node(), "options"));
  // 受控：以插件给的 `value` 为准，没有对应选项（含空串）时显示占位文字；完全没给 `value` 时由这里记住。
  const own = signal<string | null>(null);
  const value = computed(() => {
    const chosen = session.choice(props.node().id);
    if (chosen !== undefined) return chosen;
    const given = props.node().p?.value;
    return typeof given === "string" ? given : own();
  });
  return (
    <Select
      value={value()}
      options={items()}
      placeholder={optStr(props.node().p, "placeholder")}
      disabled={bool(props.node(), "disabled")}
      accessibilityLabel={optStr(props.node().p, "placeholder") ?? label("select")}
      onChange={(next) => {
        own.set(next);
        session.choose(props.node().id, next);
      }}
    />
  );
}

/** 输入框本地草稿：用户输入立即显示；插件未确认或输入框聚焦时帧里的值不覆盖它。 */
function useDraft(node: () => ViewNode) {
  const { session } = usePortable();
  const id = untracked(() => node().id);
  const draft = signal(untracked(() => str(node().p, "value")));
  const focused = signal(false);
  effect(() => {
    const value = str(node().p, "value");
    if (session.isPending(id) || focused()) return;
    draft.set(value);
  });
  return {
    draft,
    onChange(value: string) {
      if (value === untracked(draft)) return;
      draft.set(value);
      session.input(id, value);
    },
    onFocus: () => focused.set(true),
    onBlur() {
      // 先发出，再解除聚焦保护，避免旧帧值闪回。
      session.flush(id);
      focused.set(false);
    },
    onSubmit() {
      session.flush(id);
      session.send(id, { type: "submit", value: untracked(draft) });
    },
  };
}

export function InputNode(props: Props) {
  const { label } = usePortable();
  const field = useDraft(props.node);
  return (
    <Input
      value={field.draft()}
      placeholder={optStr(props.node().p, "placeholder")}
      masked={str(props.node().p, "kind") === "password"}
      numeric={str(props.node().p, "kind") === "number"}
      disabled={bool(props.node(), "disabled")}
      accessibilityLabel={optStr(props.node().p, "placeholder") ?? label("input")}
      onChange={field.onChange}
      onFocus={field.onFocus}
      onBlur={field.onBlur}
      onSubmit={field.onSubmit}
    />
  );
}

export function TextareaNode(props: Props) {
  const { label } = usePortable();
  const field = useDraft(props.node);
  return (
    <Input
      value={field.draft()}
      rows={num(props.node(), "rows") ?? 4}
      placeholder={optStr(props.node().p, "placeholder")}
      disabled={bool(props.node(), "disabled")}
      accessibilityLabel={optStr(props.node().p, "placeholder") ?? label("input")}
      onChange={field.onChange}
      onFocus={field.onFocus}
      onBlur={field.onBlur}
    />
  );
}

export function TabsNode(props: Props) {
  const { session, label } = usePortable();
  return (
    <Tabs
      items={options(props.node(), "items")}
      value={str(props.node().p, "value")}
      accessibilityLabel={label("tabs")}
      onChange={(value) => session.send(props.node().id, { type: "change", value })}
    />
  );
}
