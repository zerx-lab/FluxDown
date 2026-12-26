// 按内容比较 JSON 数据，用来沿用没有变过的旧对象。
type Fields = Readonly<Record<string, unknown>>;

const isObject = (value: unknown): value is Fields => typeof value === "object" && value !== null;

/** 内容相同。`next` 里不能有值为 `undefined` 的字段。 */
export function sameData(previous: unknown, next: unknown): boolean {
  if (previous === next) return true;
  if (!isObject(previous) || !isObject(next) || Array.isArray(previous) !== Array.isArray(next)) return false;
  const keys = Object.keys(next);
  if (keys.length !== Object.keys(previous).length) return false;
  for (const key of keys) if (!sameData(previous[key], next[key])) return false;
  return true;
}

/** 内容没变的条目沿用旧对象。 */
export function reuseItems<T>(previous: readonly T[], next: readonly T[], keyOf: (item: T) => string): T[] {
  const known = new Map(previous.map((item) => [keyOf(item), item]));
  return next.map((item) => {
    const old = known.get(keyOf(item));
    return old !== undefined && sameData(old, item) ? old : item;
  });
}


/** 内容没变的字段沿用旧值，读它们的地方就不更新。 */
export function reuseFields<T extends object>(previous: T, next: T): T {
  const merged = { ...next };
  for (const key of Object.keys(next) as (keyof T)[]) {
    if (sameData(previous[key], next[key])) merged[key] = previous[key];
  }
  return merged;
}
