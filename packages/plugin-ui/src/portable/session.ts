// 一个可移植视图的运行状态：当前帧、输入回显保护、事件发送与图片缓存。
// 行为与 GPUI 宿主（`crates/plugin_ui/src/portable/host.rs`）一致。
import { batch, signal } from "nsh";
import type { PortableFrame, ViewEvent, ViewNode } from "../protocol";
import type { PortableBridge } from "./bridge";
import { ImageCache } from "./images";

/** 输入框 `change` 的去抖间隔（schema `debounceMs`）。 */
export const INPUT_DEBOUNCE_MS = 300;
/** 已发送但插件没有回显时，输入内容最多保护这么多帧。 */
const SENT_INPUT_GRACE_FRAMES = 2;
/** 下拉框选中后等插件回应的最长时间；插件重绘出同样的树时不会有新帧，只能靠时限放开。 */
export const CHOICE_GRACE_MS = 3000;

interface PendingInput {
  value: string;
  sent: boolean;
  framesSinceSent: number;
  timer: ReturnType<typeof setTimeout>;
}

interface PendingChoice {
  value: string;
  framesSinceSent: number;
  timer: ReturnType<typeof setTimeout>;
}

export class PortableSession {
  readonly images: ImageCache;
  private readonly current;
  private readonly sendFailure = signal<string | null>(null);
  private readonly pending = new Map<string, PendingInput>();
  private readonly pendingVersion = signal(0);
  private readonly choices = new Map<string, PendingChoice>();
  private readonly choicesVersion = signal(0);

  constructor(
    private readonly bridge: PortableBridge,
    initial: PortableFrame | undefined,
  ) {
    this.images = new ImageCache(bridge);
    this.current = signal<PortableFrame | null>(initial ?? null);
  }

  frame(): PortableFrame | null {
    return this.current();
  }

  /** 内容上方的横幅：宿主给的优先，其次是事件发送失败。 */
  banner(): string | null {
    return this.current()?.banner || this.sendFailure();
  }

  accept(next: PortableFrame): void {
    const shown = this.current();
    if (shown && next.revision < shown.revision) return;
    batch(() => {
      if (!shown || next.revision > shown.revision) {
        this.sendFailure.set(null);
        this.agePending(next.tree);
        this.images.retain(next.tree);
      }
      this.current.set(next);
    });
  }

  private agePending(tree: ViewNode): void {
    if (this.pending.size === 0 && this.choices.size === 0) return;
    const values = new Map<string, unknown>();
    const collect = (node: ViewNode) => {
      if (node.k === "input" || node.k === "textarea" || node.k === "select") values.set(node.id, node.p?.value ?? "");
      node.c?.forEach(collect);
    };
    collect(tree);
    let changed = false;
    for (const [node, entry] of this.pending) {
      if (entry.sent) entry.framesSinceSent += 1;
      if (values.get(node) === entry.value || entry.framesSinceSent >= SENT_INPUT_GRACE_FRAMES) {
        clearTimeout(entry.timer);
        this.pending.delete(node);
        changed = true;
      }
    }
    if (changed) this.pendingVersion.update((v) => v + 1);
    for (const [node, choice] of this.choices) {
      choice.framesSinceSent += 1;
      if (values.get(node) === choice.value || choice.framesSinceSent >= SENT_INPUT_GRACE_FRAMES) this.dropChoice(node);
    }
  }

  /** 发出下拉框的选择，并在插件回应前先显示它。 */
  choose(node: string, value: string): void {
    this.dropChoice(node);
    this.choices.set(node, { value, framesSinceSent: 0, timer: setTimeout(() => this.dropChoice(node), CHOICE_GRACE_MS) });
    this.choicesVersion.update((v) => v + 1);
    this.send(node, { type: "change", value });
  }

  /** 等待插件回应的选择；没有时以帧里的值为准。 */
  choice(node: string): string | undefined {
    this.choicesVersion();
    return this.choices.get(node)?.value;
  }

  private dropChoice(node: string): void {
    const choice = this.choices.get(node);
    if (!choice) return;
    clearTimeout(choice.timer);
    this.choices.delete(node);
    this.choicesVersion.update((v) => v + 1);
  }

  send(node: string, event: ViewEvent): void {
    this.bridge.call("portable.event", { node, event }).catch((error: unknown) => {
      this.sendFailure.set(error instanceof Error ? error.message : String(error));
    });
  }

  /** 用户已输入、插件尚未确认：此时帧里的值不能覆盖输入框。 */
  isPending(node: string): boolean {
    this.pendingVersion();
    return this.pending.has(node);
  }

  input(node: string, value: string): void {
    const previous = this.pending.get(node);
    if (previous) clearTimeout(previous.timer);
    this.pending.set(node, {
      value,
      sent: false,
      framesSinceSent: 0,
      timer: setTimeout(() => this.flush(node), INPUT_DEBOUNCE_MS),
    });
    if (!previous) this.pendingVersion.update((v) => v + 1);
  }

  /** 立即发出尚未发送的输入（去抖到期、失焦、回车）。 */
  flush(node: string): void {
    const entry = this.pending.get(node);
    if (!entry || entry.sent) return;
    clearTimeout(entry.timer);
    entry.sent = true;
    this.send(node, { type: "change", value: entry.value });
  }

  dispose(): void {
    for (const entry of this.pending.values()) clearTimeout(entry.timer);
    this.pending.clear();
    for (const choice of this.choices.values()) clearTimeout(choice.timer);
    this.choices.clear();
    this.images.clear();
  }
}
