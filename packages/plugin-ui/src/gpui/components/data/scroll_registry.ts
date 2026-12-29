// `Scrollbar.new(name)` 按名字配对滚动区（gpui-base 语义）：滚动容器挂载时按元素标识登记原生引用。
import { signal, type Signal, type ViewRef } from "nsh";

const named = new Map<string, Signal<ViewRef | undefined>>();

export function namedScroll(name: string): Signal<ViewRef | undefined> {
  let found = named.get(name);
  if (!found) named.set(name, (found = signal<ViewRef | undefined>(undefined)));
  return found;
}

export function attachNamedScroll(name: string | null | undefined, ref: ViewRef): void {
  if (name !== null && name !== undefined) namedScroll(name).set(ref);
}
