// 问卷的答案、校验、导航与快捷键（gpui-base `QuestionnaireState` 的行为）。
import { signal } from "nsh";
import type { InputState } from "../input_state";
import { words } from "./common";

export interface Choice {
  value: string;
  label: string;
  description: string | undefined;
  disabled: boolean;
  defaultSelected: boolean;
}

export interface Question {
  name: string;
  label: string;
  description: string | undefined;
  required: boolean;
  multiple: boolean;
  disabled: boolean;
  choices: Choice[];
  input: { state: InputState; label: string; disabled: boolean } | undefined;
}

interface Answer {
  choices: string[];
  freeform: string | null;
  skipped: boolean;
  attempted: boolean;
  error: string | null;
}

/** 单选点中后先停留片刻再进入下一题。 */
const CONFIRM_DELAY = 150;

function validate(questions: readonly Question[]): void {
  const names = new Set<string>();
  for (const question of questions) {
    if (names.has(question.name)) throw new TypeError(`Questionnaire schema is invalid: duplicate questionnaire item \`${question.name}\``);
    names.add(question.name);
    const values = new Set<string>();
    let defaults = 0;
    for (const choice of question.choices) {
      if (values.has(choice.value))
        throw new TypeError(`Questionnaire schema is invalid: duplicate choice \`${choice.value}\` in item \`${question.name}\``);
      values.add(choice.value);
      if (choice.defaultSelected) defaults++;
    }
    if (!question.multiple && defaults > 1)
      throw new TypeError(`Questionnaire schema is invalid: single-choice item \`${question.name}\` has more than one default answer`);
  }
}

export class Flow {
  private readonly version = signal(0);
  private readonly answers: Answer[];
  private index: number;
  private pending: ReturnType<typeof setTimeout> | undefined;
  /** 由视图注入：把焦点移到某题（`invalid` 时移到它的答案上）。 */
  focus: (index: number, invalid: boolean) => void = () => {};

  constructor(
    readonly questions: readonly Question[],
    readonly shortcuts: "letters" | "numbers" | undefined,
  ) {
    validate(questions);
    this.answers = questions.map((question) => {
      const choices = question.choices.filter((c) => c.defaultSelected && !c.disabled).map((c) => c.value);
      const answer: Answer = { choices, freeform: null, skipped: false, attempted: false, error: null };
      const text = question.input?.state.value() ?? "";
      if (text.trim() && !question.input!.disabled) {
        if (!question.multiple) answer.choices = [];
        answer.freeform = text;
      }
      return answer;
    });
    this.index = questions.findIndex((q) => !q.disabled);
  }

  private changed(): void {
    this.version.set(this.version() + 1);
  }
  private enabled(): number[] {
    return this.questions.flatMap((q, i) => (q.disabled ? [] : [i]));
  }

  /** 当前题下标（-1：没有可答的题）。 */
  current(): number {
    this.version();
    return this.index;
  }
  progress(): { current: number; total: number } {
    this.version();
    const enabled = this.enabled();
    return { current: enabled.indexOf(this.index) + 1, total: enabled.length };
  }
  navigation() {
    const { current, total } = this.progress();
    if (current === 0) return { previous: false, next: false, skip: false, submit: false, confirmable: false };
    const question = this.questions[this.index]!;
    return {
      previous: current > 1,
      next: current < total,
      skip: !question.required,
      submit: current === total,
      confirmable: this.answered(this.index) || this.answers[this.index]!.skipped,
    };
  }
  selected(index: number, value: string): boolean {
    this.version();
    return this.answers[index]!.choices.includes(value);
  }
  freeform(index: number): string | null {
    this.version();
    return this.answers[index]!.freeform;
  }
  error(index: number): string | null {
    this.version();
    return this.answers[index]!.error;
  }
  private answered(index: number): boolean {
    const answer = this.answers[index]!;
    return answer.choices.length > 0 || answer.freeform !== null;
  }

  /** 第 `choice` 个答案的快捷键：按可用项排位。 */
  shortcut(index: number, choice: number): string | undefined {
    const question = this.questions[index]!;
    if (!this.shortcuts || question.disabled || question.choices[choice]!.disabled) return undefined;
    const position = question.choices.slice(0, choice).filter((c) => !c.disabled).length;
    if (this.shortcuts === "letters") return position < 26 ? String.fromCharCode(65 + position) : undefined;
    return position < 9 ? String(position + 1) : undefined;
  }

  /** 选中或（多选时）切换，不确认本题。 */
  activate(index: number, value: string): void {
    const question = this.questions[index]!;
    const choice = question.choices.find((c) => c.value === value);
    if (!choice || question.disabled || choice.disabled) return;
    const answer = this.answers[index]!;
    if (question.multiple)
      answer.choices = answer.choices.includes(value) ? answer.choices.filter((v) => v !== value) : [...answer.choices, value];
    else {
      answer.choices = [value];
      answer.freeform = null;
    }
    answer.skipped = false;
    this.answerChanged(index);
  }

  /** 人的一次选择（点击、Space、Enter、快捷键）：单选随后确认本题。 */
  choose(index: number, value: string): void {
    const question = this.questions[index]!;
    if (question.disabled || question.choices.find((c) => c.value === value)?.disabled !== false) return;
    const before = this.answers[index]!.choices.join("\0") + (this.answers[index]!.freeform ?? "");
    this.activate(index, value);
    if (question.multiple || this.index !== index) return;
    if (before === value) this.confirm();
    else this.pending = setTimeout(() => this.index === index && this.confirm(), CONFIRM_DELAY);
  }

  /** 输入框文本变化：同步为自由回答。 */
  input(index: number, text: string): void {
    const question = this.questions[index]!;
    if (question.disabled || !question.input || question.input.disabled) return;
    const answer = this.answers[index]!;
    const freeform = text.trim() ? text : null;
    if (freeform === answer.freeform) return;
    answer.freeform = freeform;
    if (freeform !== null) {
      if (!question.multiple) answer.choices = [];
      answer.skipped = false;
    }
    this.answerChanged(index);
  }

  private answerChanged(index: number): void {
    clearTimeout(this.pending);
    if (this.answers[index]!.attempted) this.check(index);
    else this.answers[index]!.error = null;
    this.changed();
  }

  private check(index: number): boolean {
    const question = this.questions[index]!;
    const answer = this.answers[index]!;
    if (question.disabled || answer.skipped) return true;
    answer.attempted = true;
    answer.error = this.answered(index)
      ? null
      : question.required
        ? words("Choose an answer to continue.", "请选择一个答案后继续。")
        : words("Choose an answer or skip this question.", "请选择一个答案，或跳过此题。");
    return answer.error === null;
  }

  private move(index: number): void {
    clearTimeout(this.pending);
    if (index === this.index) return;
    this.index = index;
    this.changed();
    this.focus(index, false);
  }

  previous(): boolean {
    const enabled = this.enabled();
    const at = enabled.indexOf(this.index);
    if (at <= 0) return false;
    this.move(enabled[at - 1]!);
    return true;
  }
  next(): boolean {
    clearTimeout(this.pending);
    if (this.index < 0) return false;
    if (!this.check(this.index)) {
      this.changed();
      this.focus(this.index, true);
      return false;
    }
    const enabled = this.enabled();
    const at = enabled.indexOf(this.index);
    if (at + 1 >= enabled.length) return false;
    this.move(enabled[at + 1]!);
    return true;
  }
  skip(): boolean {
    const question = this.questions[this.index];
    if (!question || question.required) return false;
    this.answers[this.index] = { choices: [], freeform: null, skipped: true, attempted: false, error: null };
    this.changed();
    const { current, total } = this.progress();
    return current === total ? this.submit() : this.next();
  }
  submit(): boolean {
    clearTimeout(this.pending);
    let invalid = -1;
    for (const index of this.enabled()) if (!this.check(index) && invalid < 0) invalid = index;
    this.changed();
    if (invalid < 0) return true;
    this.move(invalid);
    this.focus(invalid, true);
    return false;
  }
  confirm(): boolean {
    const { current, total } = this.progress();
    if (current === 0) return false;
    return current === total ? this.submit() : this.next();
  }
}
