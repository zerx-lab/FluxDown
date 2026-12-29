// `Questionnaire` 家族：题目数据来自子节点，流程状态按挂载位置保留，题目变化时重建。
import { type Accessor, cleanup, computed, effect, type JSX, keymap, signal, Text, untracked, View, type ViewRef } from "nsh";
import { Button as BaseButton, Checkbox as BaseCheckbox } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import { blank, type Element, type Node } from "../../element";
import { keyPayload } from "../../keymap";
import { Draw } from "../../render/draw";
import { bodySize, colors } from "../../theme";
import { buttonLook } from "../button";
import { InputState } from "../input_state";
import { component, type DrawProps, type Method, provide } from "../registry";
import { boolean, focusRing, nonEmpty, noChildren, oneOf, partName, prop, refuse, typed, words } from "./common";
import { type Choice, Flow, type Question } from "./questionnaire_flow";

function questions(root: Node): Question[] {
  return root.kids.map((item) => {
    const p = item.props as { name: string; label: string; description?: string; required?: boolean; multiple?: boolean; disabled?: boolean };
    const choices: Choice[] = [];
    let input: Question["input"];
    for (const child of item.kids) {
      if (partName(child) === "QuestionnaireInput")
        input = { state: child.props.state as InputState, label: child.props.label as string, disabled: child.props.disabled === true };
      else {
        const c = child.props as { value: string; label: string; description?: string; disabled?: boolean; default_selected?: boolean };
        choices.push({ value: c.value, label: c.label, description: c.description, disabled: c.disabled === true, defaultSelected: c.default_selected === true });
      }
    }
    return {
      name: p.name,
      label: p.label,
      description: p.description,
      required: p.required === true,
      multiple: p.multiple === true,
      disabled: p.disabled === true,
      choices,
      input,
    };
  });
}

const inputIds = new WeakMap<InputState, number>();
let nextInput = 0;

/** 题目、答案或快捷键方式任一变化即重建流程。 */
function fingerprint(list: readonly Question[], shortcuts: string | undefined): string {
  return JSON.stringify([shortcuts, list], (_, value: unknown) => {
    if (!(value instanceof InputState)) return value;
    let id = inputIds.get(value);
    if (id === undefined) inputIds.set(value, (id = ++nextInput));
    return id;
  });
}

interface Focusables {
  item?: ViewRef;
  choices: (ViewRef | undefined)[];
  input?: InputState;
  /** 焦点在第几个答案上（输入框排在选项之后）；-1 表示不在答案上。 */
  at: number;
}

const answerText = () => ({ fontSize: bodySize(), lineHeight: 24, color: colors().foreground });
const secondaryText = () => ({ fontSize: 14, lineHeight: 20, color: colors().muted_foreground });

function ChoiceCard(props: { flow: Flow; question: number; choice: number; focusables: Focusables }) {
  const question = () => props.flow.questions[props.question]!;
  const choice = () => question().choices[props.choice]!;
  const disabled = () => choice().disabled || question().disabled;
  const selected = () => props.flow.selected(props.question, choice().value);
  const invalid = () => props.flow.error(props.question) !== null;
  const shortcut = () => props.flow.shortcut(props.question, props.choice);
  // 与 gpui 一致:已选中的答案上回车是确认本题,不是再切换一次;抢在控件自身的按下之前。
  const focused = signal(false);
  effect(() => {
    if (focused() && selected()) cleanup(keymap.bind("enter", () => props.flow.confirm(), { forFocus: true }));
  });
  return (
    <BaseCheckbox
      ref={(ref: ViewRef) => (props.focusables.choices[props.choice] = ref)}
      testID={`choice:${choice().value}`}
      role={question().multiple ? "checkbox" : "radio"}
      checked={selected()}
      disabled={disabled()}
      accessibilityLabel={choice().label}
      accessibilityHint={choice().description}
      onChange={() => props.flow.choose(props.question, choice().value)}
      onFocusIn={() => {
        props.focusables.at = props.choice;
        focused.set(true);
      }}
      onFocusOut={() => focused.set(false)}
      style={{
        flexDirection: "row",
        alignItems: "flex-start",
        columnGap: 10,
        width: "100%",
        minHeight: 44,
        paddingLeft: 12,
        paddingRight: 12,
        paddingTop: 10,
        paddingBottom: 10,
        borderWidth: 1,
        borderRadius: uiTheme().radius.lg,
        borderColor: invalid() ? colors().destructive : selected() ? withAlpha(colors().primary, 0.4) : colors().input,
        backgroundColor: selected() ? colors().muted : "#00000000",
        opacity: disabled() ? 0.5 : 1,
      }}
      hoverStyle={disabled() ? undefined : { backgroundColor: withAlpha(colors().foreground, 0.05) }}
      focusStyle={focusRing()}
      indicatorStyle={{
        width: 16,
        height: 16,
        marginTop: 4,
        flexShrink: 0,
        alignItems: "center",
        justifyContent: "center",
        borderWidth: 1,
        borderRadius: question().multiple ? uiTheme().radius.sm : 8,
        borderColor: selected() ? colors().primary : colors().input,
        backgroundColor: selected() ? colors().primary : colors().background,
      }}
      indicator={
        <If when={selected()}>
          <If when={question().multiple} else={<View style={{ width: 8, height: 8, borderRadius: 4, backgroundColor: colors().primary_foreground }} />}>
            <Text style={{ fontSize: 11, lineHeight: 14, fontWeight: "700", color: colors().primary_foreground }}>✓</Text>
          </If>
        </If>
      }
    >
      <View style={{ flexGrow: 1, flexShrink: 1, minWidth: 0, flexDirection: "column", rowGap: 2 }}>
        <Text style={answerText()}>{choice().label}</Text>
        <If when={choice().description}>
          <Text style={secondaryText()}>{choice().description}</Text>
        </If>
      </View>
      <If when={shortcut()}>
        <View
          accessibilityElementsHidden
          style={{
            width: 20,
            height: 20,
            marginTop: 2,
            flexShrink: 0,
            alignItems: "center",
            justifyContent: "center",
            borderWidth: 1,
            borderColor: colors().input,
            borderRadius: uiTheme().radius.md,
            backgroundColor: colors().background,
          }}
        >
          <Text style={{ fontSize: 10, lineHeight: 12, fontFamily: "monospace", fontWeight: "500", color: colors().muted_foreground }}>{shortcut()}</Text>
        </View>
      </If>
    </BaseCheckbox>
  );
}

/** 原生输入框自己吃掉回车,只能从状态的 `submit` 事件得知;每个状态只订阅一次。 */
const submits = new WeakMap<InputState, () => void>();
function onSubmit(state: InputState, handler: () => void): void {
  if (!submits.has(state)) state.on("submit", () => submits.get(state)?.());
  submits.set(state, handler);
  cleanup(() => {
    if (submits.get(state) === handler) submits.set(state, () => {});
  });
}

/** 自由回答复用带外观的 `Input`。 */
function Freeform(props: {
  flow: Flow;
  question: number;
  focusables: Focusables;
  root: Accessor<Node>;
  ink: DrawProps["ink"];
  step: (direction: 1 | -1) => void;
}) {
  const input = () => props.flow.questions[props.question]!.input!;
  const focused = signal(false);
  // 原生输入框不上报它自己用的键,焦点在内时用快捷键补上:mod+enter 确认,空输入时上下键换答案。
  effect(() => {
    if (!focused()) return;
    cleanup(keymap.bind("mod+enter", () => props.flow.confirm(), { when: "always" }));
    if (input().state.text()) return;
    cleanup(keymap.bind({ up: () => props.step(-1), down: () => props.step(1) }, { when: "always" }));
  });
  props.focusables.input = untracked(input).state;
  onSubmit(untracked(input).state, () => {
    if (untracked(input).state.text()) props.flow.confirm();
  });
  effect(() => {
    const text = input().state.text();
    untracked(() => props.flow.input(props.question, text));
  });
  const node = computed(() => {
    const field = blank("component.Input");
    field.props.state = input().state;
    field.props.accessibility_label = input().label;
    field.props.placeholder = input().state.placeholder || input().label;
    field.props.disabled = input().disabled;
    // 事件里的 `cx` 沿父链找所属视图。
    field.parent = props.root();
    return field;
  });
  return (
    <View
      onFocusIn={() => {
        props.focusables.at = props.flow.questions[props.question]!.choices.length;
        focused.set(true);
      }}
      onFocusOut={() => focused.set(false)}
      style={{ width: "100%" }}
    >
      <Draw node={node} ink={props.ink} />
    </View>
  );
}

function ActionButton(props: { label: string; primary?: boolean; trailing?: boolean; onPress: () => void }) {
  const look = () => buttonLook(props.primary ? "primary" : "default", !props.primary);
  return (
    <BaseButton
      testID={`action:${props.label}`}
      onPress={props.onPress}
      style={{
        height: 32,
        paddingLeft: 12,
        paddingRight: 12,
        alignItems: "center",
        justifyContent: "center",
        borderWidth: 1,
        borderRadius: uiTheme().radius.md,
        borderColor: look().border,
        backgroundColor: look().background,
        ...(props.trailing ? { marginLeft: "auto" as const } : null),
      }}
      hoverStyle={{ backgroundColor: look().hover }}
      activeStyle={{ backgroundColor: look().active }}
      focusStyle={focusRing()}
    >
      <Text style={{ fontSize: 14, lineHeight: 20, fontWeight: "500", color: look().foreground }}>{props.label}</Text>
    </BaseButton>
  );
}

function QuestionnaireView(props: DrawProps) {
  const shortcuts = () => props.node().props.shortcuts as "letters" | "numbers" | undefined;
  const focusables: Focusables = { choices: [], at: -1 };
  let built: { key: string; flow?: Flow; error?: string } | undefined;
  const failed = signal<string | undefined>(undefined);
  const model = computed(() => {
    const list = questions(props.node());
    const key = fingerprint(list, shortcuts());
    if (built?.key !== key) {
      try {
        built = { key, flow: untracked(() => new Flow(list, shortcuts())) };
      } catch (error) {
        built = { key, error: (error as Error).message };
      }
    }
    return built;
  });
  effect(() => failed.set(model().error));

  const flow = () => model().flow!;
  const focusAnswer = (index: number) => {
    const current = flow().current();
    const question = flow().questions[current];
    if (!question) return false;
    const slots = question.choices.map((c, i) => (c.disabled ? -1 : i)).filter((i) => i >= 0);
    if (question.input && !question.input.disabled) slots.push(question.choices.length);
    if (slots.length === 0) return false;
    const at = slots[(index + slots.length) % slots.length]!;
    focusables.at = at;
    if (at === question.choices.length) focusables.input?.focus();
    else focusables.choices[at]?.focus();
    return true;
  };
  /** 在可聚焦答案间移动；单选的选项上同时改选。 */
  const step = (direction: 1 | -1, radio: boolean): boolean => {
    const current = flow().current();
    const question = flow().questions[current];
    if (!question) return false;
    const usable = question.choices.map((c, i) => (c.disabled ? -1 : i)).filter((i) => i >= 0);
    if (question.input && !question.input.disabled) usable.push(question.choices.length);
    const from = usable.indexOf(focusables.at);
    const to = from < 0 ? (direction > 0 ? 0 : usable.length - 1) : from + direction;
    if (!focusAnswer(to)) return false;
    const choice = question.choices[focusables.at];
    if (radio && !question.multiple && choice) flow().activate(current, choice.value);
    return true;
  };

  const onKeyDown = (e: Parameters<typeof keyPayload>[0]) => {
    if (!model().flow || e.repeat) return;
    const { key, modifiers } = keyPayload(e);
    const current = flow().current();
    const question = flow().questions[current];
    if (!question) return;
    const count = [modifiers.control, modifiers.alt, modifiers.platform, modifiers.shift, modifiers.function].filter(Boolean).length;
    // 焦点在输入框时它的按键由 `Freeform` 处理。
    const typing = focusables.at === question.choices.length && question.input !== undefined;
    if (key === "enter" && count === 1 && (modifiers.control || modifiers.platform)) flow().confirm();
    else if (count !== 0 || typing) return;
    else if (key === "up" || key === "down") step(key === "up" ? -1 : 1, true);
    else if ((key === "left" || key === "right") && !question.multiple && focusables.at >= 0) step(key === "left" ? -1 : 1, true);
    else if (key === "left") flow().previous();
    else if (key === "right" && flow().navigation().confirmable) flow().next();
    else {
      const at = question.choices.findIndex((_, i) => flow().shortcut(current, i)?.toLowerCase() === key);
      if (at >= 0) {
        focusables.choices[at]?.focus();
        flow().choose(current, question.choices[at]!.value);
      }
    }
  };

  const bind = (current: Flow) => {
    current.focus = (_, invalid) =>
      queueMicrotask(() => {
        focusables.at = -1;
        if (!invalid || !focusAnswer(0)) focusables.item?.focus();
      });
  };

  const body = (): JSX.Element => (
    <Each of={[flow()]} key={(current: Flow) => current}>
      {(current: Accessor<Flow>) => {
        bind(untracked(current));
        const progress = () => current().progress();
        const navigation = () => current().navigation();
        return (
          <View style={{ flexDirection: "column", rowGap: 16, width: "100%" }}>
            <Text
              role="progressbar"
              accessibilityValue={{ min: 0, max: progress().total, now: progress().current }}
              style={{ fontSize: 12, lineHeight: 16, fontWeight: "500", color: colors().muted_foreground }}
            >
              {words(`Question ${progress().current} of ${progress().total}`, `第 ${progress().current} 题，共 ${progress().total} 题`)}
            </Text>
            {/* 只有当前题进入布局与焦点顺序。 */}
            <Each of={current().current() < 0 ? [] : [current().current()]} key={(index: number) => index}>
              {(index: Accessor<number>) => {
                const at = untracked(index);
                const question = () => current().questions[at]!;
                focusables.choices = [];
                focusables.input = undefined;
                return (
                  <View
                    ref={(ref: ViewRef) => (focusables.item = ref)}
                    focusable
                    accessibilityLabel={question().label}
                    accessibilityHint={question().description}
                    style={{ flexDirection: "column", rowGap: 16, width: "100%" }}
                  >
                    <Text role="header" style={{ fontSize: 18, lineHeight: 28, fontWeight: "500", color: colors().foreground }}>
                      {question().label}
                    </Text>
                    <If when={question().description}>
                      <Text style={secondaryText()}>{question().description}</Text>
                    </If>
                    <View role={question().multiple ? undefined : "radiogroup"} style={{ flexDirection: "column", rowGap: 8, width: "100%" }}>
                      <Each of={question().choices} key={(choice: Choice) => choice.value}>
                        {(_: Accessor<Choice>, i: Accessor<number>) => (
                          <ChoiceCard flow={current()} question={at} choice={untracked(i)} focusables={focusables} />
                        )}
                      </Each>
                      <If when={question().input}>
                        <Freeform
                          flow={current()}
                          question={at}
                          focusables={focusables}
                          root={props.node}
                          ink={props.ink}
                          step={(direction) => step(direction, false)}
                        />
                      </If>
                    </View>
                    <If when={current().error(at)}>
                      <Text role="alert" style={{ fontSize: 13, lineHeight: 18, color: colors().destructive }}>
                        {current().error(at)}
                      </Text>
                    </If>
                  </View>
                );
              }}
            </Each>
            <View style={{ flexDirection: "row", alignItems: "center", columnGap: 8, width: "100%", minWidth: 0 }}>
              <If when={navigation().previous}>
                <ActionButton label={words("Previous", "上一题")} onPress={() => current().previous()} />
              </If>
              <If when={navigation().skip}>
                <ActionButton label={words("Skip", "跳过")} trailing onPress={() => current().skip()} />
              </If>
              <If when={navigation().next}>
                <ActionButton label={words("Next", "下一题")} primary trailing={!navigation().skip} onPress={() => current().next()} />
              </If>
              <If when={navigation().submit}>
                <ActionButton label={words("Submit", "提交")} primary trailing={!navigation().skip} onPress={() => current().submit()} />
              </If>
            </View>
          </View>
        );
      }}
    </Each>
  );

  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      onKeyDown={onKeyDown}
      captureKeys={["up", "down", "mod+enter"]}
      style={{ flexDirection: "column", width: "100%", ...props.frame.style }}
    >
      <If when={failed()} else={body()}>
        <Text style={{ color: colors().destructive, fontSize: 12, lineHeight: 16 }}>{failed()}</Text>
      </If>
    </View>
  );
}

const orphan = (name: string, parent: string) => () => (
  <Text style={{ color: colors().destructive, fontSize: 12, lineHeight: 16 }}>{`${name} must be a child of ${parent}`}</Text>
);

const text = (name: string): Method => prop(name, (v) => nonEmpty(v, `${name} expects non-empty text`));
const flag = (owner: string, name: string): Method => prop(name, (v) => boolean(v, `${owner}.${name}`));

const root = component("component.Questionnaire", {
  draw: QuestionnaireView,
  methods: {
    ...refuse("Questionnaire"),
    shortcuts: prop("shortcuts", (v) => oneOf(v, ["letters", "numbers"] as const, "Questionnaire.shortcuts expects letters or numbers")),
    child: typed("Questionnaire", ["QuestionnaireItem"], ["QuestionnaireItem"]),
  },
});
const item = component("component.QuestionnaireItem", {
  draw: orphan("QuestionnaireItem", "Questionnaire"),
  methods: {
    ...refuse("QuestionnaireItem", "disabled"),
    description: text("description"),
    required: flag("QuestionnaireItem", "required"),
    multiple: flag("QuestionnaireItem", "multiple"),
    disabled: flag("QuestionnaireItem", "disabled"),
    child: typed("QuestionnaireItem", ["QuestionnaireChoice", "QuestionnaireInput"], ["QuestionnaireChoice", "QuestionnaireInput"]),
  },
});
const choice = component("component.QuestionnaireChoice", {
  draw: orphan("QuestionnaireChoice", "QuestionnaireItem"),
  methods: {
    ...refuse("QuestionnaireChoice", "disabled"),
    child: noChildren("QuestionnaireChoice does not accept children"),
    description: text("description"),
    disabled: flag("QuestionnaireChoice", "disabled"),
    default_selected: flag("QuestionnaireChoice", "default_selected"),
  },
});
const input = component("component.QuestionnaireInput", {
  draw: orphan("QuestionnaireInput", "QuestionnaireItem"),
  methods: {
    ...refuse("QuestionnaireInput", "disabled"),
    child: noChildren("QuestionnaireInput does not accept children"),
    disabled: flag("QuestionnaireInput", "disabled"),
  },
});

function filled(element: Element, props: Record<string, unknown>): Element {
  Object.assign(element.node.props, props);
  return element;
}

const pair = (make: () => Element, first: string, message: string) => ({
  new: (value: unknown, label: unknown): Element =>
    filled(make(), { [first]: nonEmpty(value, message), label: nonEmpty(label, message) }),
});

provide("gpui-component", {
  Questionnaire: { new: (id: unknown) => root(nonEmpty(id, "Questionnaire expects a non-empty id")) },
  QuestionnaireItem: pair(item, "name", "QuestionnaireItem expects a non-empty name and label"),
  QuestionnaireChoice: pair(choice, "value", "QuestionnaireChoice expects a non-empty value and label"),
  QuestionnaireInput: {
    new: (state: unknown, label: unknown): Element => {
      const message = "QuestionnaireInput expects an InputState entity and a non-empty label";
      if (!(state instanceof InputState)) throw new TypeError(message);
      return filled(input(), { state, label: nonEmpty(label, message) });
    },
  },
});
