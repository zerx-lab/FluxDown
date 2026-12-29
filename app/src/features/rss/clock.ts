// 相对时间用的时钟：应用可见时每分钟走一次。
import { cleanup, effect, signal } from "nsh";
import { appVisible } from "../../shell";

const read = () => Math.floor(Date.now() / 1000);

/** 现在，Unix 秒。 */
export const clock = signal(read());

export function startClock(): void {
  effect(() => {
    if (!appVisible()) return;
    clock.set(read());
    const timer = setInterval(() => clock.set(read()), 60_000);
    cleanup(() => clearInterval(timer));
  });
}
