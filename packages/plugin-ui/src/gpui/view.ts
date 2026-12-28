// 视图生命周期：constructor / init / render / update，对应 gpui-shell 的 View 与 Entity。
import { signal } from "nsh";
import { makeContext, callContext, type Context } from "./context";
import { blank, inPass, rootNode, type Node } from "./element";
import { Entity } from "./handles";
import { defer, flush, idle, phase, run } from "./scope";

export type ViewClass = new (props?: Record<string, unknown>) => View;

interface Renderable {
  init?(props: Record<string, unknown> | undefined, cx: Context): void;
  update?(props: Record<string, unknown> | undefined): void;
  render(cx: Context): unknown;
}

let deferInit = false;
const entities = new WeakMap<object, ViewEntity>();

export class View {
  declare init?: (props: Record<string, unknown> | undefined, cx: Context) => void;
  declare update?: (props: Record<string, unknown> | undefined) => void;
  constructor(props?: Record<string, unknown>) {
    // 脚本里直接 `new MyView(props)` 时由这里补调 init；宿主构造的视图在外面调。
    if (!deferInit) {
      const init = (this as unknown as Renderable).init;
      if (typeof init === "function") init.call(this, props, makeContext(null, null));
    }
  }
  render(_cx: Context): unknown {
    throw new TypeError("a View subclass must implement render(cx)");
  }
}

/** 任一视图重绘时加一：浮层内容跟着整个窗口重绘（gpui 每帧重新调用浮层闭包）。 */
export const frames = signal(0);

const live = new Set<ViewEntity>();
export function invalidateAll(): void {
  for (const entity of live) entity.invalidate();
}

/** gpui-shell 禁止在渲染与布局期间创建、更新、释放嵌套视图。 */
export function refuseInRender(api: string, action: string): void {
  const now = phase();
  if (now === "render" || now === "layout")
    throw new TypeError(`${api} cannot run during ${now}; ${action} retained views from init(), an event handler or a task`);
}

export class ViewEntity extends Entity {
  /** 每次需要重绘加一。 */
  readonly version = signal(0);
  released = false;
  /** `cx.new` 排队中的实体还没有实例。 */
  instance: Renderable | undefined;
  /** `release()` 已排队。 */
  private releasing = false;
  private queued = false;

  private constructor() {
    super();
  }

  get gone(): boolean {
    return this.released || this.releasing;
  }

  static of(instance: object): ViewEntity | undefined {
    return entities.get(instance);
  }

  /** 浮层内容：只有 `render` 的匿名视图。 */
  static from(instance: Renderable): ViewEntity {
    const entity = new ViewEntity();
    entity.bind(instance);
    return entity;
  }

  /** 宿主侧同步创建（根视图、面板重建）。在最外层调用时，`init` 里排队的子视图一并建完，它们的错误由这里抛出。 */
  static construct(Class: ViewClass, props?: Record<string, unknown>): ViewEntity {
    const outermost = idle();
    const entity = new ViewEntity();
    run("event", () => {
      let failed: Error | undefined;
      try {
        entity.build(Class, props);
      } finally {
        if (outermost) failed = flush();
      }
      if (failed) throw failed;
    });
    return entity;
  }

  /** `cx.new`：句柄立即返回，构造与 `init` 排队到当前宿主调用返回后。 */
  static create(Class: ViewClass, props?: Record<string, unknown>): ViewEntity {
    const entity = new ViewEntity();
    defer({
      apply: () => {
        try {
          run("event", () => entity.build(Class, props));
        } catch (error) {
          entity.released = true;
          throw error;
        }
        entity.invalidate();
      },
      drop: () => (entity.released = true),
    });
    return entity;
  }

  private bind(instance: Renderable): void {
    this.instance = instance;
    entities.set(instance, this);
  }

  private build(Class: ViewClass, props: Record<string, unknown> | undefined): void {
    deferInit = true;
    let instance: View;
    try {
      instance = new Class(props);
    } finally {
      deferInit = false;
    }
    this.bind(instance);
    instance.init?.(props, makeContext(this, null));
  }

  /** 同一次事件里多次 notify 只重绘一次。 */
  invalidate(): void {
    if (this.queued || this.released) return;
    this.queued = true;
    queueMicrotask(() => {
      this.queued = false;
      this.version.update((v) => v + 1);
      frames.update((v) => v + 1);
    });
  }

  render(): Node {
    if (this.released) throw new Error("this view was released");
    const instance = this.instance;
    // 排队中的子视图先画空，建好后重绘。
    if (!instance) return blank("div");
    return run("render", () =>
      inPass(() => {
        const root = rootNode(instance.render(callContext(this)));
        root.owner = this;
        checkChildViews(root, new Set());
        return root;
      }),
    );
  }

  set_props(props?: Record<string, unknown>): void {
    refuseInRender("entity.set_props(props)", "update");
    if (this.gone) throw new TypeError("this Entity has been released and can no longer be updated");
    defer({ apply: () => this.apply(props) });
  }

  private apply(props: Record<string, unknown> | undefined): void {
    const instance = this.instance;
    if (this.released || !instance) throw new Error("this Entity has been released and cannot be updated");
    const update = instance.update;
    if (update) {
      // 与源码一致：update 抛错时回滚实例自身的属性。
      const saved = Object.getOwnPropertyDescriptors(instance);
      try {
        run("event", () => update.call(instance, props));
      } catch (error) {
        for (const key of Reflect.ownKeys(instance)) if (!(key in saved)) Reflect.deleteProperty(instance, key);
        Object.defineProperties(instance, saved);
        throw error;
      }
    }
    this.invalidate();
  }

  mounted(): () => void {
    live.add(this);
    return () => live.delete(this);
  }

  release(): boolean {
    refuseInRender("entity.release()", "release");
    if (this.gone) return false;
    this.releasing = true;
    defer({
      apply: () => (this.released = true),
      drop: () => (this.releasing = false),
    });
    return true;
  }
}

function checkChildViews(node: Node, seen: Set<unknown>): void {
  const entity = node.props.entity;
  if (node.kind === "#view") {
    if (seen.has(entity))
      throw new Error("a child view handle can be mounted only once in one snapshot; create a second Entity for a second position");
    seen.add(entity);
  }
  for (const kid of node.kids) checkChildViews(kid, seen);
  for (const slot in node.slots) for (const child of node.slots[slot]!) checkChildViews(child, seen);
}
