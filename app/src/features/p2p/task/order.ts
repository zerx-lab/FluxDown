// 对端列表的显示顺序。主机每次都按活跃度重排，照搬会让列表一直跳。

/**
 * 留下的对端位置不变；新来的先填补离开者空出的位置，多出的接在末尾，填不满的空位才收起。
 * 顺序没有变化时返回 `previous` 本身。
 */
export function stableOrder(previous: readonly string[], next: readonly string[]): readonly string[] {
  const present = new Set(next);
  const known = new Set(previous);
  const arrivals = next.filter((key) => !known.has(key));
  let used = 0;
  let changed = false;
  const order: string[] = [];
  for (const key of previous) {
    if (present.has(key)) {
      order.push(key);
      continue;
    }
    changed = true;
    const arrival = arrivals[used];
    if (arrival !== undefined) {
      order.push(arrival);
      used += 1;
    }
  }
  if (!changed && arrivals.length === 0) return previous;
  order.push(...arrivals.slice(used));
  return order;
}
