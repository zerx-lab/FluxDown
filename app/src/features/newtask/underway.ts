// 正在提交的「去处 + 链接」。连接主机之前就登记：关掉面板再打开时，同一个链接不能在有结果之前再提交一次。
import { signal } from "nsh";
import { withoutPasswords } from "./options/model";

const entries = signal<readonly ReadonlySet<string>[]>([]);

/** 从草稿恢复的网址里没有登录信息，仍要认得出是同一个。 */
const keyOf = (target: string, url: string): string => `${target}\n${withoutPasswords(url)}`;

/** `targets` 写法同 `FormSeed.destination`，同一台设备的几种写法都给。返回的函数取消登记，有没有成功都要调用。 */
export function beginSubmit(targets: readonly string[], urls: readonly string[]): () => void {
  const entry = new Set(targets.flatMap((target) => urls.map((url) => keyOf(target, url))));
  entries.update((all) => [...all, entry]);
  return () => {
    entries.update((all) => all.filter((other) => other !== entry));
  };
}

export const isSubmitting = (targets: readonly string[], url: string): boolean =>
  entries().some((entry) => targets.some((target) => entry.has(keyOf(target, url))));
