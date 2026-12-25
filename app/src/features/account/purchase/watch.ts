// 查询还可能到账的订单。付款通知会迟到：云端先按时间关单，之后查到已付仍会开通，
// 所以过期的、已经换掉的订单都再查一段时间，免得用户为同一个套餐付两次。
import { cleanup, computed, effect, signal, untracked } from "nsh";
import type { CloudOrder } from "../../../shared/protocol";
import { RpcError } from "../../../shared/reducer";
import { appVisible, type PageHost } from "../../../shell";

const POLL_INTERVAL = 3000;
/** 看到订单过期之后再查多久。从看到时算起，不受手机时间不准影响。 */
const LATE_PAYMENT = 5 * 60_000;

interface Watched {
  /** 账号与主机；别人的订单不查。 */
  owner: string;
  order: CloudOrder;
  /** 看到它过期的时刻；还能付时为 null。 */
  closedAt: number | null;
  /** 面板上正显示着它；换了套餐或重新生成之后为 false。 */
  shown: boolean;
}

/** 只在内存里；关掉面板再打开时接着等。 */
const watched = signal<readonly Watched[]>([]);

export interface OrderWatchEvents {
  paid(order: CloudOrder): void;
  /** 正显示的订单不能再付了。 */
  closed(order: CloudOrder): void;
  /** 查了一次正显示的订单；失败时给出原因。 */
  checked(failure: unknown): void;
}

export interface OrderWatch {
  has(orderNo: string): boolean;
  /** 开始查询并显示这一笔，之前的转到后台继续查。 */
  show(order: CloudOrder): void;
  /** 不再显示，仍在后台查。 */
  hide(): void;
  /** 上次关掉面板时显示着的订单。 */
  resume(): { order: CloudOrder; closed: boolean } | null;
}

/** 在组件体内调用；面板打开且应用可见时查询，从后台回来立即查一次。 */
export function createOrderWatch(host: PageHost, userId: string, events: OrderWatchEvents): OrderWatch {
  const owner = `${host.hostId}:${userId}`;
  const mine = computed(() => watched().filter((item) => item.owner === owner));
  const others = () => watched().filter((item) => item.owner !== owner);
  const find = (orderNo: string) => untracked(mine).find((item) => item.order.orderNo === orderNo);
  const drop = (orderNo: string) => watched.update((items) => items.filter((item) => item.order.orderNo !== orderNo));
  const hide = () => watched.update((items) => items.map((item) => (item.owner === owner ? { ...item, shown: false } : item)));

  const settle = (latest: CloudOrder) => {
    const item = find(latest.orderNo);
    if (item === undefined) return;
    if (latest.status === "paid") {
      watched.set(untracked(others));
      events.paid(latest);
    } else if (latest.status === "failed") {
      drop(latest.orderNo);
      if (item.shown) events.closed(latest);
    } else if (latest.status === "expired") {
      const closedAt = item.closedAt ?? Date.now();
      if (Date.now() - closedAt >= LATE_PAYMENT) drop(latest.orderNo);
      else if (item.closedAt === null) {
        watched.update((items) => items.map((other) => (other === item ? { ...item, closedAt } : other)));
      }
      if (item.shown && item.closedAt === null) events.closed(latest);
    }
  };

  const able = computed(
    () => mine().length > 0 && appVisible() && !host.data.readonly() && Boolean(host.data.agentField("session")),
  );
  effect(() => {
    if (!able()) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const check = async (orderNo: string) => {
      try {
        const latest = await host.rpc.agent.order.get({ orderNo });
        if (stopped) return;
        if (find(orderNo)?.shown) events.checked(null);
        settle(latest);
      } catch (failure) {
        if (stopped) return;
        // 付款结果只能由云端给出：查不到就说明，并继续查。
        if (find(orderNo)?.shown) events.checked(failure);
        if (failure instanceof RpcError && failure.appCode === "notFound") drop(orderNo);
      }
    };
    const round = async () => {
      await Promise.all(untracked(mine).map((item) => check(item.order.orderNo)));
      if (!stopped) timer = setTimeout(() => void round(), POLL_INTERVAL);
    };
    untracked(() => void round());
    cleanup(() => {
      stopped = true;
      clearTimeout(timer);
    });
  });

  return {
    has: (orderNo) => mine().some((item) => item.order.orderNo === orderNo),
    show(order) {
      hide();
      watched.update((items) => [...items, { owner, order, closedAt: null, shown: true }]);
    },
    hide,
    resume() {
      const item = untracked(mine).find((other) => other.shown);
      return item === undefined ? null : { order: item.order, closed: item.closedAt !== null };
    },
  };
}
